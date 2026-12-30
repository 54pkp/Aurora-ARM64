//! Library: sidebar game list, library home with shelves, and game pages.

use ui::widgets::EditMenu;
use i18n::t;
use super::{Entry, entries};

#[path = "library_launch_hint.rs"]
pub(crate) mod launch_hint;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod lepton_stop;
#[path = "library_compat_label.rs"]
pub(crate) mod compat_label;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "download_builds.rs"]
mod download_builds;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) enum DownloadTiming {
    AvailableWindow(u8, u8),
    Planned(String),
}

pub(crate) use copy_update_plans::{CopyUpdateCandidate, CopyUpdateOutcome, CopyUpdateReject};

mod copy_update_plans {
    use i18n::t;
    use model::{AppId, InstallState, InstalledGame, OwnedApp};
    use std::collections::HashMap;
    use std::path::{Component, Path, PathBuf};

    /// Read-only volume witness for an installed copy's library root.
    #[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct VolumeWitness {
        pub mount_point: PathBuf,
        pub canonical_root: PathBuf,
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn volume_witness(id: &local::odin_storage::LibraryId) -> VolumeWitness {
        VolumeWitness {
            mount_point: id.mount_point().to_path_buf(),
            canonical_root: id.canonical_root().to_path_buf(),
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum CopyUpdateReject {
        Soundtrack,
        HeldRequiresReview,
        AppBusy,
        IncompleteScan,
        MissingMount,
        DuplicateOrAmbiguousCopy,
        CopyMissing,
        BranchMismatch,
        UnsafeDirectory,
        TargetUnavailable,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum CopyUpdateOutcome {
        Queued {
            app_id: AppId,
            library: PathBuf,
        },
        DeferredSameAppActive {
            app_id: AppId,
            library: PathBuf,
            active_library: Option<PathBuf>,
        },
        Rejected {
            app_id: AppId,
            library: PathBuf,
            reason: CopyUpdateReject,
        },
    }

    /// Read-only per-installation update candidate.
    /// Unknown update delta bytes stay `None` and never borrow `size_on_disk`
    /// or historical `last_update_bytes`.
    #[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct CopyUpdateCandidate {
        pub app_id: AppId,
        pub base_title: String,
        pub display_title: String,
        pub library: PathBuf,
        pub install_dir: PathBuf,
        pub volume_label: String,
        pub volume: Option<VolumeWitness>,
        pub preferred_copy: bool,
        pub required: bool,
        pub installed_build: Option<(u64, String)>,
        pub target_build: Option<u64>,
        pub delta_bytes: Option<u64>,
    }

    impl CopyUpdateCandidate {
        /// Project onto the Downloads row tuple `(AppId, title, delta_bytes, library, required)`.
        /// Unknown delta projects to `0` so the UI leaves the byte subtitle blank.
        pub(crate) fn to_update_row(&self) -> (AppId, String, u64, PathBuf, bool) {
            (
                self.app_id,
                self.display_title.clone(),
                self.delta_bytes.unwrap_or(0),
                self.library.clone(),
                self.required,
            )
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(super) fn receipt_fingerprint(&self) -> egui::Id {
            egui::Id::new((
                self.app_id,
                &self.library,
                &self.install_dir,
                &self.volume_label,
                self.volume.as_ref().map(|v| (&v.mount_point, &v.canonical_root)),
                self.preferred_copy,
                self.required,
                self.installed_build.as_ref(),
                self.target_build,
                self.delta_bytes,
            ))
        }
    }

    pub(super) fn same_copy(a: &InstalledGame, b: &InstalledGame) -> bool {
        a.app_id == b.app_id
            && a.library == b.library
            && a.install_dir == b.install_dir
            && a.state == b.state
            && a.last_updated == b.last_updated
            && a.last_update_bytes == b.last_update_bytes
            && a.size_on_disk == b.size_on_disk
    }

    pub(super) fn valid_copy_layout(game: &InstalledGame) -> bool {
        if game.app_id == 0
            || game.library.as_os_str().is_empty()
            || game.install_dir.as_os_str().is_empty()
            || game.library.components().any(|c| matches!(c, Component::ParentDir))
            || game.install_dir.components().any(|c| matches!(c, Component::ParentDir))
            || !game.library.to_str().is_some_and(|s| !s.chars().any(char::is_control))
            || !game.install_dir.to_str().is_some_and(|s| !s.chars().any(char::is_control))
        {
            return false;
        }
        let Some(folder) = game
            .install_dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        game.install_dir == game.library.join("steamapps").join("common").join(folder)
    }

    pub(super) fn generic_branch_matches(selected: &str, observed: Option<&(u64, String)>) -> bool {
        selected.is_empty()
            || observed.is_some_and(|(build, branch)| *build != 0 && branch == selected)
    }

    pub(super) fn public_release_for_branch<'a>(
        app: &'a OwnedApp,
        id: AppId,
        name: &str,
    ) -> Option<&'a model::Branch> {
        if id == 0 || app.app_id != id || app.is_dlc() || name.is_empty() || name.trim() != name {
            return None;
        }
        let mut matches = app.branches.iter().filter(|b| b.name == name);
        matches
            .next()
            .filter(|b| !b.password && b.build_id != 0 && matches.next().is_none())
    }

    pub(super) fn validate_copy_identity(
        all_copies: &[InstalledGame],
        libraries: &[PathBuf],
        incomplete_scans: &[PathBuf],
        target: &InstalledGame,
        strict_layout: bool,
        require_volume: bool,
        volume_of: &impl Fn(&Path) -> Option<VolumeWitness>,
    ) -> Result<Option<VolumeWitness>, CopyUpdateReject> {
        if target.app_id == 0 {
            return Err(CopyUpdateReject::CopyMissing);
        }
        if incomplete_scans.iter().any(|p| p == &target.library) {
            return Err(CopyUpdateReject::IncompleteScan);
        }
        if !libraries.iter().any(|p| p == &target.library) {
            return Err(CopyUpdateReject::MissingMount);
        }
        if strict_layout && !valid_copy_layout(target) {
            return Err(CopyUpdateReject::UnsafeDirectory);
        }
        let mut same_app_hits = all_copies.iter().filter(|row| {
            row.app_id == target.app_id
                && (row.library == target.library || row.install_dir == target.install_dir)
        });
        if !same_app_hits.next().is_some_and(|row| same_copy(row, target))
            || same_app_hits.next().is_some()
        {
            return Err(CopyUpdateReject::DuplicateOrAmbiguousCopy);
        }
        if all_copies
            .iter()
            .any(|row| row.app_id != target.app_id && row.install_dir == target.install_dir)
        {
            return Err(CopyUpdateReject::DuplicateOrAmbiguousCopy);
        }
        let volume = volume_of(&target.library);
        if require_volume && volume.is_none() {
            return Err(CopyUpdateReject::MissingMount);
        }
        if let Some(ref vol) = volume {
            let target_folder = target.install_dir.file_name();
            for row in all_copies {
                if row.app_id == target.app_id && row.library != target.library {
                    if let Some(other_vol) = volume_of(&row.library)
                        && other_vol.canonical_root == vol.canonical_root
                        && other_vol.mount_point == vol.mount_point
                    {
                        return Err(CopyUpdateReject::DuplicateOrAmbiguousCopy);
                    }
                } else if row.app_id != target.app_id
                    && target_folder.is_some()
                    && row.install_dir.file_name() == target_folder
                    && let Some(other_vol) = volume_of(&row.library)
                    && other_vol.canonical_root == vol.canonical_root
                    && other_vol.mount_point == vol.mount_point
                {
                    return Err(CopyUpdateReject::DuplicateOrAmbiguousCopy);
                }
            }
        }
        Ok(volume)
    }

    pub(super) fn resolve_exact_copy<'a>(
        all_copies: &'a [InstalledGame],
        libraries: &[PathBuf],
        incomplete_scans: &[PathBuf],
        app_id: AppId,
        library: &Path,
        strict_layout: bool,
        require_volume: bool,
        volume_of: &impl Fn(&Path) -> Option<VolumeWitness>,
    ) -> Result<(&'a InstalledGame, Option<VolumeWitness>), CopyUpdateReject> {
        if incomplete_scans.iter().any(|p| p == library) {
            return Err(CopyUpdateReject::IncompleteScan);
        }
        if !libraries.iter().any(|p| p == library) {
            return Err(CopyUpdateReject::MissingMount);
        }
        let mut matches = all_copies
            .iter()
            .filter(|g| g.app_id == app_id && g.library == library);
        let Some(copy) = matches.next() else {
            return Err(CopyUpdateReject::CopyMissing);
        };
        if matches.next().is_some() {
            return Err(CopyUpdateReject::DuplicateOrAmbiguousCopy);
        }
        let volume = validate_copy_identity(
            all_copies,
            libraries,
            incomplete_scans,
            copy,
            strict_layout,
            require_volume,
            volume_of,
        )?;
        Ok((copy, volume))
    }

    fn sanitized_component(path: &Path) -> Option<&str> {
        path.file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && !n.chars().any(char::is_control))
    }

    pub(super) fn base_volume_label(
        library: &Path,
        steam_root: &Path,
        mount_point: Option<&Path>,
    ) -> String {
        let role = if !steam_root.as_os_str().is_empty() && library == steam_root {
            t!("Main library")
        } else {
            t!("Additional library")
        };
        match mount_point.and_then(sanitized_component) {
            Some(name) => format!("{role} · {name}"),
            None => role.into(),
        }
    }

    fn disambiguate_path_tail(library: &Path, depth: usize) -> String {
        let parts: Vec<&str> = library
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => s.to_str().filter(|s| !s.is_empty() && !s.chars().any(char::is_control)),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            return String::new();
        }
        let start = parts.len().saturating_sub(depth.max(1));
        parts[start..].join("/")
    }

    pub(super) fn volume_labels_for_app(
        copies: &[(&Path, Option<&Path>)],
        steam_root: &Path,
    ) -> HashMap<PathBuf, String> {
        let mut labels: Vec<(PathBuf, String)> = copies
            .iter()
            .map(|(lib, mount)| ((*lib).to_path_buf(), base_volume_label(lib, steam_root, *mount)))
            .collect();
        let count_collisions = |items: &[(PathBuf, String)]| {
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for (_, label) in items {
                *counts.entry(label.as_str()).or_insert(0) += 1;
            }
            counts
                .into_iter()
                .filter(|(_, count)| *count > 1)
                .map(|(label, _)| label.to_owned())
                .collect::<Vec<_>>()
        };
        for depth in [1usize, 2, 4, usize::MAX] {
            let collisions = count_collisions(&labels);
            if collisions.is_empty() {
                break;
            }
            for (lib, label) in &mut labels {
                if collisions.iter().any(|c| c == label) {
                    let base = copies
                        .iter()
                        .find(|(p, _)| *p == lib.as_path())
                        .map(|(p, m)| base_volume_label(p, steam_root, *m))
                        .unwrap_or_else(|| label.clone());
                    let tail = disambiguate_path_tail(lib, depth);
                    if !tail.is_empty() && !base.ends_with(&tail) {
                        *label = format!("{base} · {tail}");
                    }
                }
            }
        }
        labels.into_iter().collect()
    }

    pub(super) fn format_update_row_title(
        base_title: &str,
        volume_label: &str,
        include_volume: bool,
    ) -> String {
        if !include_volume || volume_label.is_empty() {
            base_title.to_owned()
        } else if base_title.trim().is_empty() {
            volume_label.to_owned()
        } else {
            format!("{base_title} · {volume_label}")
        }
    }

    #[derive(Clone, Copy)]
    pub(super) struct CopyPlanInput<'a> {
        pub all_copies: &'a [InstalledGame],
        pub preferred_games: &'a [InstalledGame],
        pub libraries: &'a [PathBuf],
        pub incomplete_scans: &'a [PathBuf],
        pub steam_root: &'a Path,
        pub online: bool,
        pub strict_layout: bool,
        pub require_volume: bool,
        pub allow_catalog_available: bool,
    }

    pub(super) fn plan_copy_updates<'a, 'b, 'c>(
        input: &CopyPlanInput<'a>,
        is_excluded_app: impl Fn(AppId) -> bool,
        app_info: impl Fn(AppId) -> Option<&'b OwnedApp>,
        app_name: impl Fn(AppId, &str) -> String,
        selected_branch: impl Fn(AppId) -> &'c str,
        volume_of: &impl Fn(&Path) -> Option<VolumeWitness>,
        mut observed_build: impl FnMut(&InstalledGame) -> Option<(u64, String)>,
    ) -> Vec<CopyUpdateCandidate> {
        let mut total_copies: HashMap<AppId, usize> = HashMap::new();
        let mut app_volume_inputs: HashMap<AppId, Vec<(&Path, Option<PathBuf>)>> = HashMap::new();
        for g in input.all_copies {
            *total_copies.entry(g.app_id).or_insert(0) += 1;
            let mount = volume_of(&g.library).map(|v| v.mount_point);
            let entries = app_volume_inputs.entry(g.app_id).or_default();
            if !entries.iter().any(|(lib, _)| *lib == g.library.as_path()) {
                entries.push((g.library.as_path(), mount));
            }
        }
        let app_labels: HashMap<AppId, HashMap<PathBuf, String>> = app_volume_inputs
            .iter()
            .map(|(&id, list)| {
                let refs: Vec<(&Path, Option<&Path>)> =
                    list.iter().map(|(lib, m)| (*lib, m.as_deref())).collect();
                (id, volume_labels_for_app(&refs, input.steam_root))
            })
            .collect();

        let mut candidates = Vec::new();
        for game in input.all_copies {
            let id = game.app_id;
            if is_excluded_app(id)
                || !matches!(game.state, InstallState::Installed | InstallState::UpdateRequired)
            {
                continue;
            }
            let Ok(volume) = validate_copy_identity(
                input.all_copies,
                input.libraries,
                input.incomplete_scans,
                game,
                input.strict_layout,
                input.require_volume,
                volume_of,
            ) else {
                continue;
            };
            let observed = observed_build(game);
            let selected = selected_branch(id);
            let required = game.state == InstallState::UpdateRequired;
            if input.online && !generic_branch_matches(selected, observed.as_ref()) {
                continue;
            }
            let app = app_info(id);
            let target_build = observed.as_ref().and_then(|(build, branch)| {
                (*build != 0)
                    .then(|| {
                        app.and_then(|a| public_release_for_branch(a, id, branch))
                            .map(|r| r.build_id)
                    })
                    .flatten()
            });
            let available = input.allow_catalog_available
                && observed
                    .as_ref()
                    .zip(target_build)
                    .is_some_and(|((build, _), latest)| *build != 0 && latest != *build);
            if required || available {
                let base_title = app_name(id, &game.name);
                let volume_label = app_labels
                    .get(&id)
                    .and_then(|map| map.get(&game.library))
                    .cloned()
                    .unwrap_or_else(|| {
                        base_volume_label(
                            &game.library,
                            input.steam_root,
                            volume.as_ref().map(|v| v.mount_point.as_path()),
                        )
                    });
                let include_volume = total_copies.get(&id).copied().unwrap_or(0) > 1
                    || (!input.steam_root.as_os_str().is_empty()
                        && game.library.as_path() != input.steam_root);
                let display_title =
                    format_update_row_title(&base_title, &volume_label, include_volume);
                let preferred_copy = input.preferred_games.iter().any(|p| same_copy(p, game));
                candidates.push(CopyUpdateCandidate {
                    app_id: id,
                    base_title,
                    display_title,
                    library: game.library.clone(),
                    install_dir: game.install_dir.clone(),
                    volume_label,
                    volume,
                    preferred_copy,
                    required,
                    installed_build: observed,
                    target_build,
                    delta_bytes: None,
                });
            }
        }

        candidates.sort_by(|a, b| {
            model::cmp_ignore_case(&a.base_title, &b.base_title)
                .then_with(|| a.app_id.cmp(&b.app_id))
                .then_with(|| b.preferred_copy.cmp(&a.preferred_copy))
                .then_with(|| b.required.cmp(&a.required))
                .then_with(|| {
                    (a.library.as_path() != input.steam_root)
                        .cmp(&(b.library.as_path() != input.steam_root))
                })
                .then_with(|| a.library.cmp(&b.library))
                .then_with(|| a.install_dir.cmp(&b.install_dir))
        });
        candidates
    }

    /// Explicit automatic-update copy selection policy for one AppID:
    /// - At most ONE copy per AppID (never bypasses the single-writer queue).
    /// - Never implicitly switches a copy whose installed branch differs from `selected_branch`.
    /// - Preferred copy wins whenever it is valid, branch-compatible, and due.
    /// - Explicit exception: when preferred is not due (up-to-date, unmounted,
    ///   branch-incompatible, or ambiguous) and exactly one other valid copy is due,
    ///   update that unique copy.
    /// - If two or more non-preferred copies are due, fail closed (`AmbiguousNonPreferred`).
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum AutoCopySelection<'a> {
        None,
        Preferred(&'a InstalledGame),
        ExceptionUnique(&'a InstalledGame),
        AmbiguousNonPreferred,
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    impl<'a> AutoCopySelection<'a> {
        pub(super) fn selected(self) -> Option<&'a InstalledGame> {
            match self {
                Self::Preferred(g) | Self::ExceptionUnique(g) => Some(g),
                Self::None | Self::AmbiguousNonPreferred => None,
            }
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn select_automatic_update_copy<'a>(
        all_copies: &'a [InstalledGame],
        preferred: Option<&InstalledGame>,
        libraries: &[PathBuf],
        incomplete_scans: &[PathBuf],
        app_id: AppId,
        selected_branch: &str,
        app: Option<&OwnedApp>,
        strict_layout: bool,
        require_volume: bool,
        volume_of: &impl Fn(&Path) -> Option<VolumeWitness>,
        read_build: &mut impl FnMut(&InstalledGame) -> Option<(u64, String)>,
        is_release_skipped: &impl Fn(&str, u64) -> bool,
    ) -> AutoCopySelection<'a> {
        let mut due: Vec<&'a InstalledGame> = Vec::new();
        for g in all_copies.iter().filter(|g| g.app_id == app_id) {
            if !matches!(g.state, InstallState::Installed | InstallState::UpdateRequired) {
                continue;
            }
            if validate_copy_identity(
                all_copies,
                libraries,
                incomplete_scans,
                g,
                strict_layout,
                require_volume,
                volume_of,
            )
            .is_err()
            {
                continue;
            }
            let observed = read_build(g);
            if !selected_branch.is_empty()
                && !observed
                    .as_ref()
                    .is_some_and(|(build, branch)| *build != 0 && branch == selected_branch)
            {
                continue;
            }
            let copy_due = match g.state {
                InstallState::UpdateRequired => {
                    if let Some((build, branch)) = observed.as_ref().filter(|(b, _)| *b != 0) {
                        let eff_branch = if !selected_branch.is_empty() {
                            selected_branch
                        } else {
                            branch.as_str()
                        };
                        match app.and_then(|a| public_release_for_branch(a, app_id, eff_branch)) {
                            Some(rel) => !is_release_skipped(eff_branch, rel.build_id),
                            None => *build != 0,
                        }
                    } else {
                        true
                    }
                }
                InstallState::Installed => observed.as_ref().is_some_and(|(build, branch)| {
                    if *build == 0 {
                        return false;
                    }
                    let eff_branch = if !selected_branch.is_empty() {
                        selected_branch
                    } else {
                        branch.as_str()
                    };
                    app.and_then(|a| public_release_for_branch(a, app_id, eff_branch))
                        .is_some_and(|rel| {
                            rel.build_id != *build && !is_release_skipped(eff_branch, rel.build_id)
                        })
                }),
                InstallState::Downloading | InstallState::Unknown => false,
            };
            if copy_due {
                due.push(g);
            }
        }
        if let Some(pref_due) =
            preferred.and_then(|pref| due.iter().copied().find(|g| same_copy(g, pref)))
        {
            return AutoCopySelection::Preferred(pref_due);
        }
        match due.as_slice() {
            [] => AutoCopySelection::None,
            [only] => AutoCopySelection::ExceptionUnique(only),
            _ => AutoCopySelection::AmbiguousNonPreferred,
        }
    }
}
#[path = "library_news.rs"]
mod news;
#[path = "library_sort.rs"]
pub(crate) mod sort;
#[path = "whats_new.rs"]
pub(crate) mod whats_new;
#[path = "cloud_browser.rs"]
mod cloud_browser;
#[path = "library_props.rs"]
mod props;
pub(crate) use props::{capsule as game_art_capsule, ArtworkPicker, clear_custom_art, custom_art, hero as game_art_hero, logo as game_art_logo};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "library_archive.rs"]
pub(crate) mod archive;
use client::Command;
use egui::containers::menu::SubMenu;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use local::manage::{Progress, VerifyReport};
use model::{AppId, InstalledGame, SteamId, art};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use ui::{Theme, icons, widgets as w};

/// Aurora-owned launch preferences, not executable names or raw environment.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PluginWrapperChoices {
    armada_control: bool,
    lsfg_vk: bool,
    vela: bool,
    mangohud: bool,
    mangohud_dlsym: bool,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl PluginWrapperChoices {
    fn empty(&self) -> bool { *self == Self::default() }

    fn attach(self, args: client::LaunchArgs) -> client::LaunchArgs {
        let mut approved = args.plugin_wrappers().clone();
        approved.armada_control = self.armada_control;
        approved.lsfg_vk = self.lsfg_vk;
        approved.vela = self.vela;
        approved.mangohud = self.mangohud;
        approved.mangohud_dlsym = self.mangohud_dlsym;
        args.with_plugin_wrappers(approved)
    }

    fn edit(&mut self, ui: &mut Ui) {
        ui.checkbox(&mut self.armada_control, "Armada Control");
        if ui.checkbox(&mut self.lsfg_vk, "LSFG-VK + SGSR").changed() && self.lsfg_vk {
            self.vela = false;
        }
        if ui.checkbox(&mut self.vela, "Vela").changed() && self.vela {
            self.lsfg_vk = false;
        }
        if ui.checkbox(&mut self.mangohud, "MangoHud").changed() && !self.mangohud {
            self.mangohud_dlsym = false;
        }
        ui.add_enabled_ui(self.mangohud, |ui| {
            ui.checkbox(&mut self.mangohud_dlsym, "MangoHud --dlsym");
        });
    }
}

/// Separate private store: never serialize wrapper authority in generic extension state,
/// remote launch arguments, Steam settings or shortcut VDFs. Keys disclose no launch text.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WrapperFile {
    aurora_wrapper_format: u8,
    games: BTreeMap<AppId, PluginWrapperChoices>,
    shortcuts: BTreeMap<String, PluginWrapperChoices>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl WrapperFile {
    const LIMIT: u64 = 1024 * 1024;

    fn shortcut_key(g: &CustomGame) -> String {
        use sha2::{Digest, Sha256};
        let mut key = Sha256::new();
        key.update(b"aurora.launch-wrappers.shortcut.v1\0");
        key.update(serde_json::to_vec(&(g.owner_account_id, &g.exe, &g.args, &g.start_dir, g.steam_app_id))
            .expect("serializing strings and integer IDs into a vector is infallible"));
        format!("{:x}", key.finalize())
    }

    fn capture(lib: &Library) -> Self {
        Self {
            aurora_wrapper_format: 1,
            games: lib.games.iter().filter(|(_, g)| !g.plugin_wrappers.empty()).map(|(&id, g)| (id, g.plugin_wrappers)).collect(),
            shortcuts: lib.custom.iter().filter(|g| !g.plugin_wrappers.empty()).map(|g| (Self::shortcut_key(g), g.plugin_wrappers)).collect(),
        }
    }

    fn restore(self, lib: &mut Library) {
        for (id, prefs) in self.games {
            lib.games.entry(id).or_default().plugin_wrappers = prefs;
        }
        for g in &mut lib.custom {
            g.plugin_wrappers = self.shortcuts.get(&Self::shortcut_key(g)).copied().unwrap_or_default();
        }
    }

    fn read(dir: &std::path::Path) -> std::io::Result<Option<Self>> {
        use std::{fs, io::{self, Read}, os::unix::fs::{MetadataExt, OpenOptionsExt}};
        let meta = fs::symlink_metadata(dir)?;
        let uid = unsafe { libc::geteuid() };
        if !dir.is_absolute() || !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let file = match fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(dir.join("games.json")) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != uid || meta.nlink() != 1 || meta.mode() & 0o077 != 0 || meta.len() > Self::LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(Self::LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > Self::LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
        let data: Self = serde_json::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        if data.aurora_wrapper_format != 1 { return Err(io::ErrorKind::InvalidData.into()); }
        Ok(Some(data))
    }

    fn write(&self, dir: &std::path::Path) -> std::io::Result<()> {
        use std::io::{self, Write};
        // Refuse to replace an unrelated, unrecognized, or redirected games.json.
        Self::read(dir)?;
        let bytes = serde_json::to_vec(self).map_err(|_| io::ErrorKind::InvalidData)?;
        if bytes.len() as u64 > Self::LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join("games.json")).map_err(|err| err.error)?;
        Ok(())
    }
}

/// An edit token is never just an AppID or its current text: the saved
/// revision seals even an A -> B -> A edit, and owner/app bind the token.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LaunchOptionsSnapshot {
    owner: SteamId,
    app: AppId,
    pub text: String,
    pub revision: u64,
}

#[cfg(test)]
impl LaunchOptionsSnapshot {
    /// Capture each synthetic edit through the real book's comparison and
    /// revision logic, without opening the private on-disk store.
    pub(crate) fn fixture_history(owner: SteamId, app: AppId, edits: &[&str]) -> Vec<Self> {
        let mut book = LaunchOptionsBook::default();
        edits
            .iter()
            .map(|&edit| {
                let expected = book.snapshot(owner, app);
                book = book
                    .compared(owner, app, &expected, edit)
                    .expect("valid synthetic launch options edit");
                book.snapshot(owner, app)
            })
            .collect()
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchOptionsBook {
    accounts: BTreeMap<SteamId, BTreeMap<AppId, LaunchOptionsRecord>>,
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchOptionsRecord { text: String, revision: u64 }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl LaunchOptionsBook {
    const LIMIT: u64 = 2 * 1024 * 1024;
    fn snapshot(&self, owner: SteamId, app: AppId) -> LaunchOptionsSnapshot {
        let row = self.accounts.get(&owner).and_then(|rows| rows.get(&app));
        LaunchOptionsSnapshot {
            owner, app,
            text: row.map(|r| r.text.clone()).unwrap_or_default(),
            revision: row.map_or(0, |r| r.revision),
        }
    }

    fn text(&self, owner: SteamId, app: AppId) -> &str {
        self.accounts.get(&owner).and_then(|rows| rows.get(&app))
            .map_or("", |record| record.text.as_str())
    }

    fn valid(&self) -> bool {
        self.accounts.iter().all(|(&owner, rows)| owner != 0 &&
            rows.iter().all(|(&app, r)| app != 0 && r.revision != 0
                && r.text.len() <= 64 * 1024))
    }

    fn compared(&self, owner: SteamId, app: AppId, expected: &LaunchOptionsSnapshot,
                next: &str) -> Option<Self> {
        if owner == 0 || app == 0 || self.snapshot(owner, app) != *expected
            || next.len() > 64 * 1024 { return None; }
        if next == expected.text { return Some(self.clone()); }
        let revision = expected.revision.checked_add(1)?;
        let mut candidate = self.clone();
        candidate.accounts.entry(owner).or_default().insert(app,
            LaunchOptionsRecord { text: next.to_owned(), revision });
        Some(candidate)
    }
}

/// Only this private native file is authoritative; the former app-only args
/// remain in generic extension settings for compatibility, never inherited.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl LaunchOptionsBook {
    const FILE: &'static str = "steam-launch-options-v1.json";

    fn locked_dir(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
        use std::{fs, io, os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}}};
        let fd = fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(dir)?;
        let meta = fd.metadata()?;
        if !dir.is_absolute() || !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // One writer to this private config directory at a time. Do not wait
        // in the input thread: a busy writer is a failed save, not success.
        if unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }

    fn read(dir: &std::path::Path) -> std::io::Result<Self> {
        use std::{fs, io::{self, Read}, os::unix::fs::{MetadataExt, OpenOptionsExt}};
        let meta = fs::symlink_metadata(dir)?;
        let uid = unsafe { libc::geteuid() };
        if !dir.is_absolute() || !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let file = match fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(dir.join(Self::FILE)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != uid || meta.nlink() != 1 || meta.mode() & 0o077 != 0
            || meta.len() > Self::LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
        let mut bytes = Vec::new();
        file.take(Self::LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > Self::LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
        let book: Self = serde_json::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        if !book.valid() { return Err(io::ErrorKind::InvalidData.into()); }
        Ok(book)
    }

    fn store_compared(dir: &std::path::Path, owner: SteamId, app: AppId,
        expected: &LaunchOptionsSnapshot, next: &str) -> std::io::Result<Self> {
        use std::io::{self, Write};
        let lock = Self::locked_dir(dir)?;
        let before = Self::read(dir)?;
        let candidate = before.compared(owner, app, expected, next)
            .ok_or(io::ErrorKind::InvalidData)?;
        if candidate != before {
            let bytes = serde_json::to_vec(&candidate).map_err(|_| io::ErrorKind::InvalidData)?;
            if bytes.len() as u64 > Self::LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            tmp.write_all(&bytes)?;
            tmp.as_file().sync_all()?;
            // Recheck persisted state under the held lock before replacement.
            if Self::read(dir)? != before { return Err(io::ErrorKind::InvalidData.into()); }
            tmp.persist(dir.join(Self::FILE)).map_err(|e| e.error)?;
            lock.sync_all()?;
        }
        let actual = Self::read(dir)?;
        if actual != candidate { return Err(io::ErrorKind::InvalidData.into()); }
        Ok(actual)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn exact_legacy_verify_copy(copies: &[InstalledGame], roots: &[PathBuf], selected: &InstalledGame) -> bool {
    if selected.app_id == 0 || !matches!(selected.state, model::InstallState::Installed | model::InstallState::UpdateRequired)
        || !roots.contains(&selected.library) { return false; }
    let mut current = copies.iter().filter(|row| row.app_id == selected.app_id
        || row.install_dir == selected.install_dir);
    current.next().is_some_and(|row| row.app_id == selected.app_id
        && row.library == selected.library && row.install_dir == selected.install_dir
        && row.state == selected.state && row.last_updated == selected.last_updated
        && row.size_on_disk == selected.size_on_disk) && current.next().is_none()
}

/// Drafts live solely in the current Properties visit, never in Library's
/// saved preference map (which is read by AutoInstall).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DlcDraftScope {
    pub owner:model::SteamId, pub epoch:u64, pub app:AppId, pub visit:u64,
    pub(crate) native:bool, pub(crate) source:Option<(PathBuf,PathBuf,u64,Option<u64>)>,
}
impl DlcDraftScope {
    pub(crate) fn matches_game(&self,g:&model::InstalledGame)->bool {
        self.app==g.app_id && self.source.as_ref()==Some(&(g.library.clone(),g.install_dir.clone(),g.size_on_disk,g.last_updated))
    }
}
#[derive(Clone)]
pub(crate) struct DlcDraft {
    pub scope:DlcDraftScope, pub(crate) last_frame:u64,
    pub baseline_enabled:BTreeSet<AppId>, pub baseline_disabled:BTreeSet<AppId>,
    pub enabled:BTreeSet<AppId>, pub disabled:BTreeSet<AppId>,
    pub branch:String, pub language:String,
}
impl DlcDraft {
    pub(crate) fn matches(&self,scope:&DlcDraftScope,snap:&crate::builtin::library::GameManageSnapshot,frame:u64)->bool {
        self.scope==*scope && frame.checked_sub(self.last_frame).is_some_and(|n|n<=1)
            &&self.baseline_enabled==snap.enabled_dlc && self.baseline_disabled==snap.disabled_dlc
            &&self.branch==snap.branch && self.language==snap.language
    }
    pub(crate) fn current_preferences(&self,snap:&crate::builtin::library::GameManageSnapshot)->bool {
        self.baseline_enabled==snap.enabled_dlc && self.baseline_disabled==snap.disabled_dlc
            &&self.branch==snap.branch && self.language==snap.language
    }
    pub(crate) fn set(&mut self,dlc:AppId,enable:bool) {
        if enable {self.enabled.insert(dlc);self.disabled.remove(&dlc);}
        else {self.disabled.insert(dlc);self.enabled.remove(&dlc);}
    }
    pub(crate) fn desired(&self,dlc:AppId,installed:bool,has_content:bool,has_install:bool)->bool {
        if has_install&&has_content {(installed&&!self.disabled.contains(&dlc))||self.enabled.contains(&dlc)}
        else {!self.disabled.contains(&dlc)}
    }
}

type DlcDepotRow = (u32, u64, u64, Option<AppId>);

#[derive(Clone, Copy, Debug)]
pub(crate) enum DlcReviewError {
    Unavailable,
    Ineligible(AppId),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DlcChoiceSource {
    Target(Vec<DlcDepotRow>),
    Installed(Vec<DlcDepotRow>),
    Shared(Vec<DlcDepotRow>),
    EntitlementOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct VerifiedDlcChoice {
    enable: bool,
    source: DlcChoiceSource,
    file_change: bool,
}

fn dlc_depot_key(row: &DlcDepotRow) -> (u32, u64) { (row.0, row.1) }

fn dlc_choice_delta(draft: &DlcDraft) -> Option<BTreeMap<AppId, bool>> {
    let ids = draft.enabled.symmetric_difference(&draft.baseline_enabled)
        .chain(draft.disabled.symmetric_difference(&draft.baseline_disabled))
        .copied().collect::<BTreeSet<_>>();
    ids.into_iter().map(|id| {
        let enable = draft.enabled.contains(&id);
        (id != 0 && id != draft.scope.app && enable != draft.disabled.contains(&id))
            .then_some((id, enable))
    }).collect()
}

fn verify_dlc_choices<'a>(
    app: &model::OwnedApp,
    owned: &HashSet<AppId>,
    child_for: impl Fn(AppId) -> Option<&'a model::OwnedApp>,
    draft: &DlcDraft,
    request: &client::download::InstallRequest,
    installed: &[DlcDepotRow],
    target: &[DlcDepotRow],
) -> Result<BTreeMap<AppId, VerifiedDlcChoice>, DlcReviewError> {
    use DlcReviewError::{Ineligible, Unavailable};
    let delta = dlc_choice_delta(draft).ok_or(Unavailable)?;
    let old_ids = installed.iter().map(|row| row.0).collect::<HashSet<_>>();
    let physical_old = installed.iter().map(dlc_depot_key).collect::<HashSet<_>>();
    let physical_target = target.iter().map(dlc_depot_key).collect::<HashSet<_>>();
    let mut choices = BTreeMap::new();
    let mut shared_ids: HashSet<_> = app.depots.iter().filter(|d| d.shared_install)
        .map(|d| d.id).collect();

    for (id, enable) in delta {
        let child = child_for(id).filter(|d| owned.contains(&id) && d.app_id == id
            && d.is_dlc() && d.parent == Some(app.app_id)).ok_or(Ineligible(id))?;
        // Unknown child content must not masquerade as an entitlement-only pack.
        let declared = app.depots.iter().filter(|d| d.dlc_app == Some(id)).chain(child.depots.iter());
        shared_ids.extend(declared.clone().filter(|d| d.shared_install).map(|d| d.id));
        let old_rows = installed.iter().filter(|d| d.3 == Some(id)).copied().collect::<Vec<_>>();
        let target_rows = target.iter().filter(|d| d.3 == Some(id)).copied().collect::<Vec<_>>();
        let adds = target_rows.iter().any(|d| !physical_old.contains(&dlc_depot_key(d)));
        let removes = old_rows.iter().any(|d| !physical_target.contains(&dlc_depot_key(d)));
        let file_change = adds || removes;
        let exact_target = |depot: &model::DepotInfo, manifest: u64| {
            depot.id != 0 && manifest != 0
                && (depot.os.is_empty() || depot.os.split(',').any(|os| os.trim() == request.platform.as_str()))
                && depot.manifests.iter().any(|(branch, gid, _)| branch == &request.branch && *gid == manifest)
        };
        let verified_target = |rows: &[DlcDepotRow]| {
            !rows.is_empty() && rows.iter().all(|row| app.depots.iter().any(|dep|
                dep.dlc_app == Some(id) && dep.id == row.0 && exact_target(dep, row.1)))
        };

        let source = if !enable && removes {
            // Removal authority comes from the selected installed copy, not a
            // hypothetical download on the current branch. Shared files stay.
            if target_rows.iter().any(|row| !shared_ids.contains(&row.0)) {
                return Err(Ineligible(id));
            }
            DlcChoiceSource::Installed(old_rows)
        } else if enable && verified_target(&target_rows)
            && target_rows.iter().any(|row| !shared_ids.contains(&row.0)) {
            DlcChoiceSource::Target(target_rows)
        } else if declared.clone().next().is_none() && old_rows.is_empty() && target_rows.is_empty() {
            DlcChoiceSource::EntitlementOnly
        } else if !declared.clone().any(|dep| !dep.shared_install) {
            // A shared-only pack isn't a download plan. Require an explicit
            // reference to the same eligible manifest on both sides.
            let shared = installed.iter().filter(|row| physical_target.contains(&dlc_depot_key(row))
                && declared.clone().any(|dep| dep.shared_install && dep.id == row.0 && exact_target(dep, row.1)))
                .copied().collect::<Vec<_>>();
            if shared.is_empty() || file_change { return Err(Ineligible(id)); }
            DlcChoiceSource::Shared(shared)
        } else if !enable && old_rows.is_empty() && target_rows.is_empty() {
            // Disabling a not-yet-installed pack can be preference-only, but
            // prove it has an eligible source with the same worker picker.
            let mut enabled_request = request.clone();
            enabled_request.skip_dlc.retain(|dlc| *dlc != id);
            if !enabled_request.add_dlc.contains(&id) {
                enabled_request.add_dlc = enabled_request.add_dlc.iter().copied().chain(std::iter::once(id)).collect();
            }
            let mut rows = client::download::pick_depots(app, owned, &enabled_request, &old_ids)
                .into_iter().filter(|d| d.dlc_app == Some(id))
                .map(|d| d.manifest(&request.branch).map(|(gid, bytes)| (d.id, gid, bytes, d.dlc_app)))
                .collect::<Option<Vec<_>>>().ok_or(Ineligible(id))?;
            rows.sort_unstable();
            if !verified_target(&rows) || rows.windows(2).any(|p| p[0].0 == p[1].0) {
                return Err(Ineligible(id));
            }
            DlcChoiceSource::Target(rows)
        } else {
            return Err(Ineligible(id));
        };
        choices.insert(id, VerifiedDlcChoice { enable, source, file_change });
    }
    // Both directions matter: every reviewed choice needs independent evidence,
    // and every file change must belong to a reviewed choice on this exact copy.
    for (from, against, adding) in [(target, &physical_old, true), (installed, &physical_target, false)] {
        for row in from.iter().filter(|row| !against.contains(&dlc_depot_key(row))) {
            if shared_ids.contains(&row.0) || !row.3.is_some_and(|id|
                choices.get(&id).is_some_and(|change| change.enable == adding && change.file_change)) {
                return Err(row.3.map_or(Unavailable, Ineligible));
            }
        }
    }
    // Even a same-manifest pick must not change what counts as a base depot.
    let base = |rows: &[DlcDepotRow]| rows.iter().filter(|row| row.3.is_none())
        .map(dlc_depot_key).collect::<Vec<_>>();
    if base(installed) != base(target) { return Err(Unavailable); }
    Ok(choices)
}

fn resolve_dlc_catalog(
    state: &client::State,
    draft: &DlcDraft,
    request: &mut client::download::InstallRequest,
    installed: &[DlcDepotRow],
) -> Result<(Vec<DlcDepotRow>, (u64, u64), BTreeMap<AppId, VerifiedDlcChoice>), DlcReviewError> {
    use DlcReviewError::Unavailable;
    let apps = state.apps.as_ref().ok_or(Unavailable)?;
    let app = apps.get(&draft.scope.app).filter(|app| !app.is_dlc()
        && app.app_id == draft.scope.app && app.app_id == request.app_id).ok_or(Unavailable)?;
    let mut releases = app.branches.iter().filter(|b| b.name == request.branch && b.build_id != 0);
    let release = releases.next().map(|b| (b.build_id, b.updated)).ok_or(Unavailable)?;
    if releases.next().is_some() { return Err(Unavailable); }
    let owned = apps.keys().copied().collect::<HashSet<_>>();
    let old = installed.iter().map(|d| d.0).collect::<HashSet<_>>();
    request.platform.clear();
    request.platform = client::download::platform_for(app, request, &old).to_owned();
    let mut target = client::download::pick_depots(app, &owned, request, &old).into_iter()
        .map(|d| d.manifest(&request.branch).filter(|(gid, _)| *gid != 0 && d.id != 0)
            .map(|(gid, size)| (d.id, gid, size, d.dlc_app)))
        .collect::<Option<Vec<_>>>().ok_or(Unavailable)?;
    target.sort_unstable();
    if target.is_empty() || target.windows(2).any(|p| p[0].0 == p[1].0) { return Err(Unavailable); }
    let choices = verify_dlc_choices(app, &owned, |id| apps.get(&id), draft, request, installed, &target)?;
    Ok((target, release, choices))
}

/// Exact worker-facing frozen payload. No request is reconstructed at confirmation.
#[derive(Clone)]
pub(crate) struct FrozenDlcReview {
    pub draft:DlcDraft,
    pub request:client::download::InstallRequest,
    pub installed_build:(u64,String),
    pub installed_language:Option<String>,
    pub installed_depots:Vec<(u32,u64,u64,Option<AppId>)>,
    pub target_depots:Vec<(u32,u64,u64,Option<AppId>)>,
    pub release:(u64,u64),
    pub(crate) choices: BTreeMap<AppId, VerifiedDlcChoice>,
}
impl FrozenDlcReview {
    pub(crate) fn has_choices(&self) -> bool { !self.choices.is_empty() }

    pub(crate) fn has_file_changes(&self) -> bool {
        self.choices.values().any(|change| change.file_change)
    }

    pub(crate) fn preference_only_count(&self) -> usize {
        self.choices.values().filter(|change| !change.file_change).count()
    }

    fn catalog_matches(&self, state: &client::State) -> bool {
        let mut request = self.request.clone();
        resolve_dlc_catalog(state, &self.draft, &mut request, &self.installed_depots)
            .is_ok_and(|(target, release, choices)| request.platform == self.request.platform
                && target == self.target_depots && release == self.release && choices == self.choices)
    }

    fn verified_preferences(&self, snap: &GameManageSnapshot) -> Option<(BTreeSet<AppId>, BTreeSet<AppId>)> {
        if self.choices.is_empty() || !self.draft.current_preferences(snap)
            || !dlc_choice_delta(&self.draft).is_some_and(|delta| delta.len() == self.choices.len()
                && delta.iter().all(|(id, enable)| self.choices.get(id).is_some_and(|choice| choice.enable == *enable))) {
            return None;
        }
        let mut enabled = snap.enabled_dlc.clone();
        let mut disabled = snap.disabled_dlc.clone();
        for (&id, choice) in &self.choices {
            if choice.enable {
                enabled.insert(id);
                disabled.remove(&id);
            } else {
                disabled.insert(id);
                enabled.remove(&id);
            }
        }
        Some((enabled, disabled))
    }

    pub(crate) fn same_as(&self,other:&Self)->bool{
        self.draft.scope==other.draft.scope&&self.draft.enabled==other.draft.enabled&&self.draft.disabled==other.draft.disabled
            &&self.draft.baseline_enabled==other.draft.baseline_enabled&&self.draft.baseline_disabled==other.draft.baseline_disabled
            &&self.draft.branch==other.draft.branch&&self.draft.language==other.draft.language
            &&self.installed_build==other.installed_build&&self.installed_language==other.installed_language
            &&self.installed_depots==other.installed_depots&&self.target_depots==other.target_depots&&self.release==other.release
            &&self.choices==other.choices
            &&serde_json::to_value(&self.request).ok().zip(serde_json::to_value(&other.request).ok()).is_some_and(|(a,b)|a==b)
    }
}
/// Per-game options the user can change.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct GameSettings {
    /// Extra launch arguments.
    args: String,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[serde(default, skip)] // Stored only in Aurora's private games.json, not extension state.
    plugin_wrappers: PluginWrapperChoices,
    /// DLC the user turned off.
    disabled_dlc: BTreeSet<AppId>,
    /// DLC the user turned on after installing (added on the next update).
    enabled_dlc: BTreeSet<AppId>,
    /// Version branch ("" = installed/public).
    branch: String,
    beta_code: String,
    /// Stable disk values: 0 inherits, 1 on launch, 2 high priority, 3 explicit normal.
    auto_update: u8,
    /// 0 global, 1 allow, 2 never.
    background: u8,
    /// 0 default, 1 force on, 2 force off.
    controller: u8,
    #[serde(default = "yes")]
    overlay_on: bool,
    private: bool,
    /// Empty keeps the installed game's language, independent of the UI locale.
    language: String,
    notes: String,
    /// Steam Cloud turned off for this game (on by default, like Steam).
    cloud_off: bool,
}

// A saved choice describes the next request, not the installed version.
pub(crate) fn display_branch<'a>(choice: &'a str, installed: &'a str) -> &'a str {
    if !choice.is_empty() { choice } else if !installed.is_empty() { installed } else { "public" }
}

fn visible_release<'a>(branches: &'a [model::Branch], branch: &str) -> Option<&'a model::Branch> {
    if client::STANDALONE_ARM && (branch.is_empty() || branch.trim() != branch) {
        return None;
    }
    let mut found = branches.iter().filter(|b| b.name == branch);
    let b = found.next()?;
    (found.next().is_none() && b.build_id != 0 && (!client::STANDALONE_ARM || !b.password)).then_some(b)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn pending_change_facts(
    id: AppId, held: bool, queued: bool, status: Option<&model::DownloadStatus>,
    worker: Option<(AppId,u64)>,
) -> bool {
    held || queued || status.is_some_and(|d| d.verifying())
        || (worker.is_some_and(|(app, _)| app == id)
            && status.is_none_or(|d| matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)))
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn pending_change(state: &client::State, id: AppId) -> bool {
    // Identical admission predicate; shared pure facts enable an offline
    // worker-before-first-tick regression without creating a download.
    pending_change_facts(id, state.download_held(id), state.download_queue.contains(&id),
        state.downloads.get(&id), state.held.worker())
}

fn game_download_preferences(language: &str, branch: &str, installed: Option<&InstalledGame>, app: Option<&model::OwnedApp>) -> (String, String) {
    let (previous, beta, _) = installed.map(|g| client::ipc::manifest_info(g.app_id, &g.install_dir)).unwrap_or_default();
    let ui = if previous.is_none() && language.is_empty() { client::ipc::steam_ui_language() } else { None };
    let current = client::game_language::resolve(app, language, previous.as_deref(), ui.as_deref()).current;
    let branch = if !branch.is_empty() { branch.to_owned() } else if !beta.is_empty() { beta } else { "public".into() };
    (current, branch)
}

impl Default for GameSettings {
    fn default() -> Self {
        Self {
            args: String::new(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            plugin_wrappers: Default::default(),
            disabled_dlc: BTreeSet::new(),
            enabled_dlc: BTreeSet::new(),
            branch: String::new(),
            beta_code: String::new(),
            auto_update: 0,
            background: 0,
            controller: 0,
            overlay_on: true,
            private: false,
            language: String::new(),
            notes: String::new(),
            cloud_off: false,
        }
    }
}

fn yes() -> bool {
    true
}

enum Dialog {
    Uninstall,
    /// One-time notice before the first Steam-DRM game launches: it starts
    /// through a background Steam instance. Play confirms and launches.
    DrmNotice { id: AppId, install_dir: PathBuf, args: client::LaunchArgs },
}

/// A Steam-DRM (SteamStub) game: it starts through a background Steam instance
/// (the headless host, or the official client when that can't run), which is what
/// the one-time notice is about.
fn is_steam_drm(mode: &client::LaunchMode) -> bool {
    match mode {
        client::LaunchMode::HeadlessHost { steam_drm } => *steam_drm,
        client::LaunchMode::OfficialSteam { anti_cheat } => anti_cheat == client::STEAM_DRM,
        _ => false,
    }
}

/// Library filters like Steam's: any choice within a group, every group must match.
#[derive(Clone, Default)]
struct AdvFilters {
    /// 0 installed, 1 not installed, 2 played, 3 never played.
    play: BTreeSet<u8>,
    kinds: BTreeSet<String>,
    genres: BTreeSet<u32>,
    features: BTreeSet<u32>,
    deck: BTreeSet<u8>,
}

impl AdvFilters {
    fn count(&self) -> usize {
        self.play.len() + self.kinds.len() + self.genres.len() + self.features.len() + self.deck.len()
    }
}

const GENRES: &[(u32, &str)] = &[
    (1, "Action"), (25, "Adventure"), (4, "Casual"), (23, "Indie"), (29, "Massively Multiplayer"), (9, "Racing"),
    (3, "RPG"), (28, "Simulation"), (18, "Sports"), (2, "Strategy"), (37, "Free to Play"), (70, "Early Access"),
    (56, "Utilities"), (59, "Game Development"), (51, "Animation & Modeling"), (57, "Video Production"),
];

const FEATURES: &[(u32, &str)] = &[
    (2, "Single-player"), (1, "Multi-player"), (9, "Co-op"), (38, "Online co-op"), (24, "Shared/split screen"),
    (28, "Full controller support"), (22, "Steam Achievements"), (23, "Steam Cloud"), (29, "Steam Trading Cards"),
    (30, "Steam Workshop"), (44, "Remote Play Together"), (41, "Remote Play on TV"),
];

/// A named group of games the player made, like Steam's collections.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Collection {
    name: String,
    games: BTreeSet<AppId>,
    /// Set when it came from Steam (its id there), so it stays in step.
    #[serde(default)]
    steam_id: Option<String>,
}

/// A launch held back because saves changed both here and in Steam Cloud.
struct CloudHold {
    app: AppId,
    args: client::LaunchArgs,
    report: model::CloudReport,
    scope: client::LaunchScope,
    watch: Option<crate::bigpicture::cloud_conflict::ChoiceWatch>,
    cancel_wait: Option<std::time::Instant>,
    cancel_rejected: bool,
    opened_frame: Option<u64>,
    draft: Option<(crate::bigpicture::cloud_conflict::ConflictAction, u64)>,
}

// A live local record has a process-local incarnation even when every stored
// byte matches a removed record. A held draft keeps its token alive, so a
// replacement cannot reuse it. This is not a disk, launch or collection ID.
#[derive(Clone, Debug, Default)]
struct ShortcutPropertyInstance(Arc<()>);

impl PartialEq for ShortcutPropertyInstance {
    fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
}
impl Eq for ShortcutPropertyInstance {}

/// A game added by hand (not from Steam).
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct CustomGame {
    name: String,
    exe: String,
    args: String,
    /// Kept on this account's Aurora shortcut, never indexed by a colliding numeric app ID.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[serde(default, skip)] // Stored only in Aurora's private games.json, not extension state.
    plugin_wrappers: PluginWrapperChoices,
    /// Steam's StartDir can differ from the program directory, especially for shared launchers.
    start_dir: String,
    /// Steam shortcut app id (when imported from `shortcuts.vdf`), so Linux
    /// can reuse Steam's existing Proton prefix in `steamapps/compatdata/`.
    #[serde(default)]
    steam_app_id: Option<u32>,
    // Only an explicit import of a visible shortcut establishes provenance.
    // Older entries and automatically backfilled IDs have no such proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visible_import_owner: Option<SteamId>,
    // Local collection eligibility survives a user rename. Never read this
    // marker in plugin-facing metadata; visible_import_owner remains the
    // separate, stricter sharing authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    collection_import_owner: Option<SteamId>,
    // Also cover explicitly selected hidden/unnamed entries and local renames.
    // This is not permission to share a title with plugins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prefix_owner: Option<SteamId>,
    /// Signed-in SteamID that owns this Aurora-managed non-Steam shortcut.
    /// `None` only for legacy unscoped entries (migrated on sign-in) or
    /// unauthenticated/offline sessions. Never written to Steam's `shortcuts.vdf`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_account_id: Option<SteamId>,
    /// Optional local custom cover image path, stored strictly in Aurora's
    /// local metadata (never written back to Steam's `shortcuts.vdf`, and
    /// preserved on idempotent re-import).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_cover: Option<String>,
    /// Optional user tags configured in Aurora (preserved on idempotent re-import).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    /// Optional collection names configured in Aurora (preserved on idempotent re-import).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    collections: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shortcut_entity: Option<String>,
    #[serde(skip)]
    property_instance: ShortcutPropertyInstance,
    #[serde(default)]
    shortcut_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shortcut_compat: Option<String>,
}

impl CustomGame {
    fn key(&self) -> egui::Id {
        egui::Id::unique((
            "aurora-shortcut",
            self.owner_account_id,
            &self.exe,
            &self.args,
            &self.start_dir,
            self.steam_app_id,
        ))
    }

    fn already_imported(&self, s: &local::shortcuts::Shortcut) -> bool {
        already_imported_shortcut(self.steam_app_id, &self.exe, &self.start_dir, &self.args, s)
    }

    fn normalize(&mut self) {
        fn strip_balanced_quotes(s: &str) -> String {
            let trimmed = s.trim();
            for q in ['"', '\''] {
                if let Some(inner) = trimmed.strip_prefix(q).and_then(|rest| rest.strip_suffix(q)) {
                    return inner.to_owned();
                }
            }
            trimmed.to_owned()
        }
        self.exe = strip_balanced_quotes(&self.exe);
        self.start_dir = strip_balanced_quotes(&self.start_dir);
        self.name = self.name.trim().to_owned();
    }
}

/// Properties are Aurora metadata, not Steam VDF or plugin publisher data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShortcutPropertyValues {
    pub(crate) name: String,
    pub(crate) exe: String,
    pub(crate) start_dir: String,
    pub(crate) args: String,
    pub(crate) pin: Option<String>,
    // None is the publisher's default; Some(None) explicitly clears a cover.
    pub(crate) cover: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShortcutPropertyDraft {
    pub(crate) owner: SteamId,
    pub(crate) key: egui::Id,
    pub(crate) plugin: bool,
    entity: String,
    fingerprint: String,
    revision: u64,
    instance: Option<ShortcutPropertyInstance>,
    pub(crate) values: ShortcutPropertyValues,
}

impl ShortcutPropertyDraft {
    // A verified Save may change the visible key, literals and revision, but
    // may only re-anchor the same account, source and live record.
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        self.owner == other.owner && self.plugin == other.plugin
            && self.entity == other.entity && self.instance == other.instance
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortcutPropertyRecord {
    owner: SteamId,
    plugin: bool,
    revision: u64,
    anchors: Vec<String>,
    values: ShortcutPropertyValues,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortcutPropertyBook {
    records: BTreeMap<String, ShortcutPropertyRecord>,
}

/// A newly imported entity must not inherit an old deleted import's shelf
/// memberships just because owner/id/name/target happen to be identical.
fn new_collection_import_entity(owner: SteamId, app: AppId) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or_else(|_| String::from("clock-unavailable"), |d| d.as_nanos().to_string());
    shortcut_property_digest(&("local-collection-import-v1", owner, app,
        std::process::id(), SERIAL.fetch_add(1, Ordering::Relaxed), stamp))
}

fn shortcut_property_digest(value: &impl Serialize) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"aurora.shortcut.properties.v1\0");
    digest.update(serde_json::to_vec(value).expect("serializable shortcut metadata"));
    format!("{:x}", digest.finalize())
}

impl ShortcutPropertyBook {
    const LIMIT: u64 = 4 * 1024 * 1024;
    fn read(dir: &std::path::Path) -> std::io::Result<Self> {
        use std::io::{self, Read};
        let root = std::fs::symlink_metadata(dir)?;
        if !dir.is_absolute() || !root.is_dir() || local::is_symlink_or_reparse(&root) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if root.uid() != unsafe { libc::geteuid() } || root.mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let path = dir.join("shortcut-properties-v1.json");
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err),
        };
        if !meta.is_file() || local::is_symlink_or_reparse(&meta) || meta.len() > Self::LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
        }
        let file = options.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > Self::LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.uid() != unsafe { libc::geteuid() } || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let mut bytes = Vec::new();
        file.take(Self::LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > Self::LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
        serde_json::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    /// Compare the actual file, replace atomically, and verify the exact readback
    /// before publishing the new key or any success toast. Never rewrite a
    /// corrupt/unrecognized file or an already changed revision.
    fn commit(&self, dir: &std::path::Path, next: &Self) -> std::io::Result<()> {
        use std::io::{self, Write};
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock().map_err(|_| io::ErrorKind::Other)?;
        Self::read(dir)?;
        let lock_path = dir.join("shortcut-properties-v1.lock");
        if std::fs::symlink_metadata(&lock_path).is_ok_and(|meta|
            !meta.is_file() || local::is_symlink_or_reparse(&meta)) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)] {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).mode(0o600);
        }
        let lock = options.open(lock_path)?;
        let metadata = lock.metadata()?;
        if !metadata.is_file() { return Err(io::ErrorKind::PermissionDenied.into()); }
        #[cfg(unix)] {
            use std::os::unix::fs::MetadataExt;
            if metadata.uid() != unsafe { libc::geteuid() } || metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        if lock.try_lock().is_err() { return Err(io::ErrorKind::WouldBlock.into()); }
        if &Self::read(dir)? != self { return Err(io::ErrorKind::AlreadyExists.into()); }
        let bytes = serde_json::to_vec(next).map_err(|_| io::ErrorKind::InvalidData)?;
        if bytes.len() as u64 > Self::LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        if &Self::read(dir)? != self { return Err(io::ErrorKind::AlreadyExists.into()); }
        tmp.persist(dir.join("shortcut-properties-v1.json")).map_err(|err| err.error)?;
        if &Self::read(dir)? != next { return Err(io::ErrorKind::InvalidData.into()); }
        Ok(())
    }
}

impl CustomGame {
    fn property_values(&self) -> ShortcutPropertyValues {
        ShortcutPropertyValues {
            name: self.name.clone(), exe: self.exe.clone(), start_dir: self.start_dir.clone(),
            args: self.args.clone(), pin: self.shortcut_compat.clone(), cover: Some(self.custom_cover.clone()),
        }
    }
    fn property_fingerprint(&self) -> String {
        shortcut_property_digest(&(self.owner_account_id, self.steam_app_id, &self.property_values(),
            self.shortcut_revision, &self.shortcut_entity))
    }
    fn property_draft(&self, owner: SteamId) -> ShortcutPropertyDraft {
        let fingerprint = self.property_fingerprint();
        ShortcutPropertyDraft {
            owner, key: self.key(), plugin: false,
            entity: self.shortcut_entity.clone().unwrap_or_else(|| fingerprint.clone()),
            fingerprint, revision: self.shortcut_revision, instance: Some(self.property_instance.clone()),
            values: self.property_values(),
        }
    }
    fn apply_properties(&mut self, entity: String, revision: u64, values: ShortcutPropertyValues) {
        if self.collection_import_owner.is_none() {
            self.collection_import_owner = self.visible_import_owner.filter(|owner| Some(*owner) == self.owner_account_id);
        }
        if self.name != values.name {
            if client::STANDALONE_ARM && self.steam_app_id.is_some() {
                self.prefix_owner = self.prefix_owner.or(self.visible_import_owner);
            }
            self.visible_import_owner = None;
        }
        self.name = values.name;
        self.exe = values.exe;
        self.start_dir = values.start_dir;
        self.args = values.args;
        self.shortcut_compat = values.pin;
        self.custom_cover = values.cover.flatten();
        self.shortcut_entity = Some(entity);
        self.shortcut_revision = revision;
    }
}

fn already_imported_shortcut(id: Option<u32>, exe: &str, start_dir: &str, args: &str,
    s: &local::shortcuts::Shortcut) -> bool {
    // A renamed/edited shortcut with the same Steam ID is still the user's
    // existing entry. Share this exact predicate with the authoritative import.
    (s.app_id != 0 && id == Some(s.app_id))
        || (local::shortcuts::dedup_key(exe, start_dir, args) == s.dedup_key()
            && (s.app_id == 0 || id.is_none_or(|id| id == s.app_id)))
}

// Immutable, account-only matching data for one background display discovery.
// It carries no handles to Library/Ctx and cannot grant import authority.
pub(crate) struct ShortcutDiscoveryMatches {
    rows: Vec<(Option<u32>, String, String, String)>,
}

impl ShortcutDiscoveryMatches {
    pub(crate) fn classify(self, shortcuts: Vec<local::shortcuts::Shortcut>)
        -> Vec<(local::shortcuts::Shortcut, bool)> {
        shortcuts.into_iter().map(|s| {
            let new = !self.rows.iter().any(|(id, exe, start_dir, args)|
                already_imported_shortcut(*id, exe, start_dir, args, &s));
            (s, new)
        }).collect()
    }
}

/// A process Aurora actually launched. A shortcut ID is not a store app ID.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RunningShortcut {
    pub(crate) launch_id: u64,
    pub(crate) pid: u32,
    pub(crate) app_id: Option<u32>,
}

/// A revocable identity for the one direct non-Steam child we launched.
/// It conveys neither Steam-input/recording nor process-stop authority.
#[derive(Clone, Debug)]
pub(crate) struct ShortcutRunLease {
    pub(crate) owner: u64,
    pub(crate) launch_epoch: u64,
    pub(crate) key: egui::Id,
    pub(crate) serial: u64,
    pub(crate) pid: u32,
    pub(crate) start_ticks: u64,
    live: Arc<std::sync::atomic::AtomicBool>,
    library_lifetime: std::sync::Weak<()>,
}

impl ShortcutRunLease {
    fn new(owner: u64, launch_epoch: u64, key: egui::Id, launch: RunningShortcut,
        start_ticks: u64, library_lifetime: &Arc<()>) -> Option<Self> {
        if owner == 0 || launch_epoch == 0 || launch.launch_id == 0
            || launch.pid <= 1 || launch.pid > i32::MAX as u32 || start_ticks == 0 { return None; }
        Some(Self { owner, launch_epoch, key, serial: launch.launch_id, pid: launch.pid,
            start_ticks, live: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            library_lifetime: Arc::downgrade(library_lifetime) })
    }

    fn revoke(&self) { self.live.store(false,std::sync::atomic::Ordering::Release); }

    fn alive_flag(&self) -> bool {
        self.live.load(std::sync::atomic::Ordering::Acquire) && self.library_lifetime.strong_count()!=0
    }

    fn live_with(&self, birth: impl FnOnce(u32)->Option<u64>) -> bool {
        if !self.alive_flag() { return false; }
        if birth(self.pid)!=Some(self.start_ticks) { self.revoke(); return false; }
        self.alive_flag()
    }

    /// Recheck on the consuming worker, not merely when a view is painted.
    /// No permission can be recovered from a stale clone after revocation.
    pub(crate) fn is_live(&self) -> bool {
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        { self.live_with(shortcut_direct_child_birth) }
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        { false }
    }
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn shortcut_direct_child_stat(stat: &str, pid: u32, parent: u32) -> Option<u64> {
    let (head,tail)=stat.rsplit_once(") ")?;
    if head.split_once(" (")?.0.parse::<u32>().ok()? != pid { return None; }
    let mut f=tail.split_ascii_whitespace();
    let state=f.next()?;
    if !matches!(state,"R"|"S"|"D"|"T"|"t"|"I"|"W"|"P") { return None; }
    if f.next()?.parse::<u32>().ok()? != parent { return None; }
    // After state(3) and parent(4), field 22 is starttime.
    f.nth(17)?.parse::<u64>().ok().filter(|ticks|*ticks!=0)
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn shortcut_direct_child_birth(pid: u32) -> Option<u64> {
    let stat=||std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
        .and_then(|s|shortcut_direct_child_stat(&s,pid,std::process::id()));
    let birth=stat()?;
    let status=std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let effective=unsafe{libc::geteuid()};
    let uid=status.lines().find_map(|line|line.strip_prefix("Uid:"))?;
    if effective==0 || uid.split_ascii_whitespace().nth(1)?.parse::<u32>().ok()?!=effective { return None; }
    (stat()==Some(birth)).then_some(birth)
}

#[derive(Default)]
struct ShortcutLaunches {
    entries: HashMap<egui::Id, RunningShortcut>,
    lease: Option<ShortcutRunLease>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    last_history_serial: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    lepton_stop: Option<lepton_stop::Managed>,
    // Anonymous, process-derived, single-use receipt. Never infer exit from
    // a missing library extension, an account switch or an empty view list.
    exited: Option<u64>,
}

impl ShortcutLaunches {
    fn revoke_lease(&mut self) {
        if let Some(lease)=self.lease.take(){lease.revoke();}
    }

    fn keep_only_context(&mut self, owner:u64, epoch:u64, sole_foreground:bool) {
        if self.lease.as_ref().is_some_and(|l| !sole_foreground || l.owner!=owner || l.launch_epoch!=epoch) {
            self.revoke_lease();
        }
    }

    fn started(&mut self, key: egui::Id, launch: RunningShortcut) {
        self.revoke_lease();
        self.exited = None;
        self.entries.insert(key, launch);
    }

    fn started_with_lease(&mut self,key:egui::Id,launch:RunningShortcut,lease:Option<ShortcutRunLease>) {
        self.started(key,launch);
        if let Some(lease)=lease {
            if self.entries.len()==1 && lease.key==key && lease.serial==launch.launch_id && lease.pid==launch.pid {
                self.lease=Some(lease);
            } else { lease.revoke(); }
        }
    }

    fn matching_lease(&self, owner:u64,epoch:u64,serial:u64)->Option<&ShortcutRunLease>{
        let lease=self.lease.as_ref()?;
        (self.entries.len()==1 && lease.owner==owner && lease.launch_epoch==epoch
            && lease.serial==serial && self.entries.get(&lease.key).is_some_and(|entry|
                entry.launch_id==serial && entry.pid==lease.pid)).then_some(lease)
    }

    // Mark the exact newly registered child as a history producer, once.
    // Merely requesting Play, receiving Ok, or observing an old entry is not proof.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn admit_launch_history(
        &mut self,
        owner: SteamId,
        epoch: u64,
        key: egui::Id,
        child: RunningShortcut,
        live: impl FnOnce(&ShortcutRunLease) -> bool,
    ) -> bool {
        if child.launch_id <= self.last_history_serial {
            return false;
        }
        let Some(lease) = self.matching_lease(owner, epoch, child.launch_id) else {
            return false;
        };
        if lease.key != key || lease.pid != child.pid || !live(lease) {
            return false;
        }
        self.last_history_serial = child.launch_id;
        true
    }

    fn finished(&mut self, key: egui::Id, serial: u64, confirmed: bool) {
        if self.entries.get(&key).is_none_or(|launch| launch.launch_id != serial) {
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.lepton_stop.as_ref().is_some_and(|target| target.serial() == serial) {
            self.lepton_stop = None;
        }
        if self.lease.as_ref().is_some_and(|lease|lease.key==key && lease.serial==serial) {
            self.revoke_lease();
        }
        self.entries.remove(&key);
        self.exited = (confirmed && self.entries.is_empty()).then_some(serial);
    }

    fn running(&self) -> Vec<RunningShortcut> {
        let mut launches: Vec<_> = self.entries.values().copied().collect();
        launches.sort_by_key(|launch| (launch.launch_id, launch.pid));
        launches
    }
}

#[cfg(test)]
#[test]
fn w33_shortcut_run_lease_is_exact_revocable_and_not_resurrected() {
    let key=egui::Id::new("fixture-a");let other=egui::Id::new("fixture-b");
    let life=Arc::new(());
    let entry=|serial,pid|RunningShortcut{launch_id:serial,pid,app_id:None};
    let lease=ShortcutRunLease::new(7,9,key,entry(11,123),456,&life).unwrap();
    fn send_sync<T:Send+Sync>(){}
    send_sync::<ShortcutRunLease>();
    let mut launches=ShortcutLaunches::default();
    launches.started_with_lease(key,entry(11,123),Some(lease.clone()));
    assert!(launches.matching_lease(7,9,11).unwrap().live_with(|pid|(pid==123).then_some(456)));
    assert!(launches.matching_lease(7,10,11).is_none()&&launches.matching_lease(8,9,11).is_none());
    launches.finished(key,10,true);
    assert!(lease.live_with(|_|Some(456)));
    launches.keep_only_context(7,10,true);
    assert!(!lease.live_with(|_|Some(456)));
    launches.finished(key,11,true);

    let second=ShortcutRunLease::new(7,10,key,entry(12,123),789,&life).unwrap();
    launches.started_with_lease(key,entry(12,123),Some(second.clone()));
    assert!(!second.live_with(|_|Some(456))); // reused PID: old birth irrevocably fails
    assert!(!second.live_with(|_|Some(789)));
    launches.finished(key,12,true);
    let third=ShortcutRunLease::new(7,10,key,entry(13,123),789,&life).unwrap();
    launches.started_with_lease(key,entry(13,123),Some(third.clone()));
    let concurrent=ShortcutRunLease::new(7,10,other,entry(14,124),790,&life).unwrap();
    launches.started_with_lease(other,entry(14,124),Some(concurrent.clone()));
    assert!(!third.live_with(|_|Some(789))&&!concurrent.live_with(|_|Some(790)));
    launches.finished(key,13,true);
    assert!(launches.matching_lease(7,10,14).is_none()); // no reconstructed authority
    launches.finished(other,14,true);
    let last=ShortcutRunLease::new(7,10,key,entry(15,123),791,&life).unwrap();
    launches.started_with_lease(key,entry(15,123),Some(last.clone()));
    launches.finished(key,15,false);
    assert!(!last.live_with(|_|Some(791)));
    let orphan=ShortcutRunLease::new(7,10,key,entry(16,123),792,&life).unwrap();
    drop(life);
    assert!(!orphan.live_with(|_|Some(792)));
}

#[cfg(test)]
#[test]
fn w33_direct_child_stat_requires_pid_parent_birth_and_live_state() {
    let fixture=|pid:u32,parent:u32,state:&str,ticks:u64|{
        let mut f=vec![state.to_owned(),parent.to_string()];
        f.extend((5..22).map(|_|"0".to_owned()));f.push(ticks.to_string());
        format!("{pid} (name with ) chars) {}",f.join(" "))
    };
    assert_eq!(shortcut_direct_child_stat(&fixture(123,42,"S",456),123,42),Some(456));
    assert_eq!(shortcut_direct_child_stat(&fixture(123,42,"Z",456),123,42),None);
    assert_eq!(shortcut_direct_child_stat(&fixture(123,99,"S",456),123,42),None);
    assert_eq!(shortcut_direct_child_stat(&fixture(124,42,"S",456),123,42),None);
    assert_eq!(shortcut_direct_child_stat(&fixture(123,42,"S",0),123,42),None);
}

#[cfg(test)]
#[test]
fn w127_shortcut_exit_receipt_only_for_confirmed_last_matching_serial() {
    let mut launches = ShortcutLaunches::default();
    let key = egui::Id::new("fixture-a");
    let other = egui::Id::new("fixture-b");
    let entry = |launch_id| RunningShortcut { launch_id, pid: 123, app_id: None };
    launches.started(key, entry(7));
    launches.finished(key, 6, true); // old waiter must not remove replacement
    assert_eq!(launches.running()[0].launch_id, 7);
    assert_eq!(launches.exited, None);
    launches.finished(key, 7, false); // failed wait/unknown group
    assert!(launches.running().is_empty());
    assert_eq!(launches.exited, None);
    launches.started(key, entry(8));
    launches.started(other, entry(9));
    launches.finished(key, 8, true);
    assert_eq!(launches.exited, None);
    assert_eq!(launches.running()[0].launch_id, 9);
    launches.finished(other, 9, true);
    assert_eq!(launches.exited.take(), Some(9));
    assert_eq!(launches.exited.take(), None);
    launches.started(key, entry(10));
    launches.finished(key, 10, true);
    launches.started(key, entry(11)); // next actual launch supersedes prior receipt
    assert_eq!(launches.exited, None);
    #[cfg(target_os = "linux")]
    {
        assert!(shortcut_group_end_confirmed(Some(libc::ESRCH)));
        for errno in [None, Some(libc::EPERM), Some(libc::EINTR)] {
            assert!(!shortcut_group_end_confirmed(errno));
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CollectionShortcutRow {
    pub(crate) member: client::collections::member_identity::Member,
    pub(crate) key: egui::Id,
    pub(crate) title: String,
}

pub(crate) struct ShortcutRow {
    pub(crate) key: egui::Id,
    pub(crate) name: String,
    pub(crate) running: bool,
    /// Resolved `file://` URL when a valid local custom cover exists on disk;
    /// `None` if unset or the file is missing (safe fallback).
    pub(crate) custom_cover: Option<String>,
}

const PLUGIN_SHORTCUT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
const PLUGIN_SHORTCUT_REVALIDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Live read-only projection of a Decky plugin-owned shortcut loaded via
/// `local::shortcuts::load_plugin_shortcuts()`. Never serialized into
/// `Saved::custom` and never written to Steam's `shortcuts.vdf`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PluginShortcutEntry {
    owner: SteamId,
    shortcut: local::shortcuts::Shortcut,
    origin: local::shortcuts::ShortcutOrigin,
}

impl PluginShortcutEntry {
    fn key(&self) -> egui::Id {
        // `app_id` (> 0x8000_0000) is unique per owner in `decky-shortcuts/`, so
        // live updates to exe/launch_options/start_dir keep selection, focus,
        // and running-process tracking stable without restarting Aurora.
        egui::Id::unique(("aurora-plugin-shortcut", self.owner, self.shortcut.app_id))
    }

    fn display_name(&self) -> String {
        self.shortcut.display_name()
    }

    fn source_plugin(&self) -> Option<&str> {
        match &self.origin {
            local::shortcuts::ShortcutOrigin::Plugin { source_plugin, .. } => Some(source_plugin.as_str()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PluginShortcutFileStamp {
    exists: bool,
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl PluginShortcutFileStamp {
    fn probe_path(path: &std::path::Path) -> Self {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                #[cfg(unix)]
                use std::os::unix::fs::MetadataExt;
                Self {
                    exists: true,
                    len: meta.len(),
                    modified: meta.modified().ok(),
                    #[cfg(unix)]
                    dev: meta.dev(),
                    #[cfg(unix)]
                    ino: meta.ino(),
                    #[cfg(unix)]
                    mtime_nsec: meta.mtime_nsec(),
                    #[cfg(unix)]
                    ctime: meta.ctime(),
                    #[cfg(unix)]
                    ctime_nsec: meta.ctime_nsec(),
                }
            }
            Err(_) => Self {
                exists: false,
                len: 0,
                modified: None,
                #[cfg(unix)]
                dev: 0,
                #[cfg(unix)]
                ino: 0,
                #[cfg(unix)]
                mtime_nsec: 0,
                #[cfg(unix)]
                ctime: 0,
                #[cfg(unix)]
                ctime_nsec: 0,
            },
        }
    }

    fn probe(config_root: &std::path::Path, owner: SteamId) -> Self {
        let tag = local::shortcuts::plugin_shortcut_owner_tag(owner);
        let path = config_root.join("decky-shortcuts").join(format!("{tag}.json"));
        Self::probe_path(&path)
    }

    fn probe_vdf(steam_root: &std::path::Path, account_id: u32) -> Self {
        if account_id == 0 || steam_root.as_os_str().is_empty() {
            return Self {
                exists: false,
                len: 0,
                modified: None,
                #[cfg(unix)]
                dev: 0,
                #[cfg(unix)]
                ino: 0,
                #[cfg(unix)]
                mtime_nsec: 0,
                #[cfg(unix)]
                ctime: 0,
                #[cfg(unix)]
                ctime_nsec: 0,
            };
        }
        let path = steam_root
            .join("userdata")
            .join(account_id.to_string())
            .join("config")
            .join("shortcuts.vdf");
        Self::probe_path(&path)
    }
}

#[derive(Default)]
struct PluginShortcutCache {
    owner: Option<SteamId>,
    stamp: Option<PluginShortcutFileStamp>,
    last_checked: Option<std::time::Instant>,
    last_loaded: Option<std::time::Instant>,
    entries: Vec<PluginShortcutEntry>,
    config_root_override: Option<PathBuf>,
    /// Read-only snapshot of this account's Steam `shortcuts.vdf` app IDs and
    /// `steam_root`, used to deterministically resolve `app_id` collisions in
    /// favor of Steam's VDF (even before import) and resolve `userdata/.../grid/`.
    vdf_owner: Option<SteamId>,
    vdf_steam_root: Option<PathBuf>,
    vdf_stamp: Option<PluginShortcutFileStamp>,
    vdf_last_checked: Option<std::time::Instant>,
    vdf_app_ids: HashSet<u32>,
    /// Optional per-account local custom cover overrides for plugin shortcuts
    /// (stored in memory only; never mutates `shortcuts.vdf` or plugin JSON).
    custom_covers: HashMap<(SteamId, u32), Option<String>>,
}

/// Resolved launch parameters for a non-Steam shortcut (user-created or Decky
/// plugin-owned), carrying launch options (including `%command%`) and any
/// pinned `compatTool` (e.g. `lepton_armada`) into the launch chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedShortcutLaunch {
    pub(crate) key: egui::Id,
    pub(crate) exe: String,
    pub(crate) launch_options: String,
    pub(crate) start_dir: String,
    pub(crate) steam_app_id: Option<u32>,
    pub(crate) compat_tool: Option<String>,
    pub(crate) is_plugin: bool,
    pub(crate) source_plugin: Option<String>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    plugin_wrappers: PluginWrapperChoices,
}

/// Read-only discovery metadata only; no executable, flags or launch handle escapes this helper.
pub(crate) fn bp_discovered_shortcuts(input: Vec<(local::shortcuts::Shortcut, bool)>) -> Vec<(u32, String)> {
    let mut seen = std::collections::HashSet::new();
    input.into_iter().filter(|(s, new)| *new && !s.hidden && !s.name.trim().is_empty()
        && (s.app_id == 0 || seen.insert(s.app_id)))
        .map(|(s, _)| (s.app_id, s.display_name())).collect()
}

/// Shared by the desktop editor and the controller-facing Add flow. Choosing a file never launches it.
pub(crate) fn choose_shortcut_program() -> Option<PathBuf> {
    let dialog = if cfg!(windows) { rfd::FileDialog::new().add_filter("Programs", &["exe", "bat", "cmd", "lnk"]) }
        else { rfd::FileDialog::new() };
    dialog.pick_file()
}

#[cfg(target_os = "linux")]
fn shortcut_group_end_confirmed(errno: Option<i32>) -> bool {
    errno == Some(libc::ESRCH)
}

fn wait_for_shortcut(mut child: std::process::Child, lease: Option<ShortcutRunLease>) -> bool {
    #[cfg(target_os = "linux")]
    let pgid = child.id() as i32;
    let waited=child.wait();
    // Direct child authority expires now, not when a wrapper's process group
    // eventually disappears. Keep the old exit/stop path independent.
    if let Some(lease)=lease { lease.revoke(); }
    if waited.is_err() { return false; }
    // The launcher can exit before the game. Linux launches this command in
    // its own process group. Signal 0 checks membership without sending input.
    #[cfg(target_os = "linux")]
    {
        if pgid <= 1 { return false; }
        while unsafe { libc::kill(-pgid, 0) } == 0 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        // EPERM or an unknown error is not evidence that the game group died.
        return shortcut_group_end_confirmed(std::io::Error::last_os_error().raw_os_error());
    }
    #[cfg(not(target_os = "linux"))]
    true
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    tile: f32,
    games: HashMap<AppId, GameSettings>,
    // Legacy snapshots have no separate field. The gate is still persisted
    // by the app; loading this default must never change that gate.
    default_auto_updates: Option<bool>,
    favorites: BTreeSet<AppId>,
    hidden: BTreeSet<AppId>,
    custom: Vec<CustomGame>,
    collections: Vec<Collection>,
    /// Hides the collection groups, "+ Collection" and "Add to collection"
    /// (shown by default; Settings → Library).
    hide_collections: bool,
    /// Collapsed sidebar group keys (collections and built-in sections).
    collapsed_groups: BTreeSet<String>,
    /// Themed sidebar sorted by recent activity (Steam's clock button).
    recent_order: bool,
    /// Collections as Steam last had them, for the account they belong to:
    /// the base of the three-way merge at sign-in.
    collections_base: Option<(u64, client::collections::Collections)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    collection_owner: Option<SteamId>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    parked_collections: BTreeMap<SteamId, archive::Profile>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    device_collections: archive::Device,
    /// Linux: start every game through the official Steam client.
    through_steam: bool,
    /// Kept across restarts so a shortcut still appears if the app was
    /// closed during the download.
    pending_shortcuts: BTreeMap<AppId, std::path::PathBuf>,
}

pub(crate) use news::Reader;

/// A direct Stop control offers either the pre-existing host action or an
/// actor-issued native ticket. Missing native authority is not a host route.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryStop {
    Host(AppId),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Reviewed(AppId, client::StopReviewTicket),
}

impl LibraryStop {
    fn label(state: &client::State, id: AppId) -> &'static str {
        if crate::overlay::GameStopReview::native_ticket_required(state, id)
            && state.game_exit_status(id) != client::GameExitStatus::Available {
            crate::overlay::GameStopReview::status_text(state, id, false)
        } else { t!("Stop") }
    }

    fn unavailable_text(state: &client::State, id: AppId) -> &'static str {
        if crate::overlay::GameStopReview::native_ticket_required(state, id) {
            crate::overlay::GameStopReview::status_text(state, id, false)
        } else { t!("Unavailable") }
    }

    fn host(state: &client::State, id: AppId) -> Option<Self> {
        (!client::STANDALONE_ARM || state.account == "demo").then_some(Self::Host(id))
    }

    fn offered(state: &client::State, id: AppId) -> Option<Self> {
        if state.playing != Some(id) {
            return None;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if state.account != "demo" {
            return state.stop_review_ticket(id).map(|ticket| Self::Reviewed(id, ticket));
        }
        Self::host(state, id)
    }

    fn command(self, state: &client::State) -> Option<Command> {
        match self {
            Self::Host(id) => Self::host(state, id).map(|_| Command::StopGame { app_id: id }),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Self::Reviewed(id, ticket) => {
                // Compare current authority only. Never send a freshly acquired
                // replacement ticket on confirmation.
                (state.playing == Some(id) && state.stop_review_ticket(id) == Some(ticket))
                    .then_some(Command::StopGameReviewed { ticket })
            }
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy)]
struct StopPresentation<T> {
    target: Option<T>,
    first_frame: u64,
    last_frame: u64,
    held: bool,
    first_click: bool,
    sent_frame: Option<u64>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Default)]
struct StopInput {
    pressed: bool,
    down: bool,
    released: bool,
    on_target: bool,
    clicked: bool,
    double_clicked: bool,
    repeating_key: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl<T: Copy + PartialEq> StopPresentation<T> {
    fn empty() -> Self {
        Self { target: None, first_frame: 0, last_frame: 0, held: false, first_click: false, sent_frame: None }
    }

    fn observe(&mut self, frame: u64, target: Option<T>, input: StopInput, double: bool) -> Option<T> {
        let continuous = target.is_some() && self.target == target
            && (self.last_frame..=self.last_frame.saturating_add(1)).contains(&frame);
        if !continuous {
            self.target = target;
            self.first_frame = frame;
            self.held = false;
            self.first_click = false;
        }
        self.last_frame = frame;
        let presented = continuous && frame > self.first_frame;
        if input.pressed {
            self.held = presented && input.on_target;
        }
        let pointer = input.pressed || input.down || input.released;
        let clicked = input.clicked || (double && input.double_clicked);
        let accept = if pointer {
            let matched_release = presented && input.released && self.held && clicked;
            let accepted = matched_release && (!double || (input.double_clicked && self.first_click));
            if input.released {
                self.first_click = double && matched_release && !accepted;
            }
            accepted
        } else {
            // Keyboard and accessibility can activate the same previously
            // presented control, but cannot synthesize a row double-click.
            presented && !double && input.clicked && !input.repeating_key
        };
        if input.released || !input.down {
            self.held = false;
        }
        if accept && self.sent_frame != Some(frame) {
            self.sent_frame = Some(frame);
            self.target
        } else {
            None
        }
    }
}

fn activate_library_stop(
    _ui: &Ui, response: &egui::Response, offer: Option<LibraryStop>, double: bool,
) -> Option<LibraryStop> {
    match offer? {
        host @ LibraryStop::Host(_) => {
            (if double { response.double_clicked() } else { response.clicked() }).then_some(host)
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        reviewed @ LibraryStop::Reviewed(..) => activate_reviewed_stop(_ui, response, reviewed, double),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn activate_reviewed_stop<T: Copy + PartialEq + Send + Sync + 'static>(
    ui: &Ui, response: &egui::Response, reviewed: T, double: bool,
) -> Option<T> {
    if ui.is_sizing_pass() || ui.ctx().will_discard() {
        return None;
    }
    // Response click methods consult Context::input themselves on a real
    // CLICKED response. Never call them while the input lock is held.
    let on_target = response.is_pointer_button_down_on()
        || response.clicked_by(egui::PointerButton::Primary);
    let clicked = response.clicked();
    let double_clicked = response.double_clicked();
    let (focused, input) = ui.input(|i| (i.focused, StopInput {
        pressed: i.pointer.primary_pressed(),
        down: i.pointer.primary_down(),
        released: i.pointer.primary_released(),
        on_target,
        clicked,
        double_clicked,
        repeating_key: i.events.iter().any(|event| matches!(event, egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, ..
        })),
    }));
    let target = (focused && ui.is_visible() && response.enabled()
        && response.interact_rect.is_positive() && ui.is_rect_visible(response.interact_rect))
        .then_some((reviewed, response.interact_rect, response.layer_id));
    let frame = ui.ctx().cumulative_frame_nr();
    let key = response.id.with(("w32-library-reviewed-stop", double));
    ui.ctx().data_mut(|d| {
        let mut state = d.get_temp::<StopPresentation<_>>(key)
            .unwrap_or_else(StopPresentation::empty);
        let confirmed = state.observe(frame, target, input, double);
        d.insert_temp(key, state);
        confirmed.map(|(original, _, _)| original)
    })
}

/// Freeze the route at the actual menu presentation. If the stopped-and-
/// relaunched AppID changes route while the same popup is open, it never
/// receives a replacement ticket; closing/reopening is a new review.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn observe_stop_popup<T: Copy + PartialEq>(
    view: &mut Option<(u64, Option<T>)>, frame: u64, offered: Option<T>,
) -> Option<T> {
    let original = match *view {
        Some((last, original)) if (last..=last.saturating_add(1)).contains(&frame) => original,
        _ => offered,
    };
    *view = Some((frame, original));
    original.filter(|old| Some(*old) == offered)
}

#[cfg(test)]
mod w32_library_stop_tests {
    use super::{StopInput, StopPresentation, activate_reviewed_stop, observe_stop_popup};

    // Drive the same egui response adapter as the Linux/ARM Reviewed branch.
    // These small numbers represent review identities, not actual process tickets.
    fn with_real_response(
        double: bool,
        check: impl FnOnce(&mut dyn FnMut(u64, Option<bool>) -> (bool, bool, Option<u64>)),
    ) {
        let ctx = egui::Context::default();
        let mut center = egui::pos2(0.0, 0.0);
        let mut time = 0.0;
        let mut frame = |ticket, pressed: Option<bool>| {
            time += 0.05;
            let mut events = vec![egui::Event::PointerMoved(center)];
            if let Some(pressed) = pressed {
                events.push(egui::Event::PointerButton {
                    pos: center, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut observed = (false, false, None);
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 200.0))),
                focused: true, time: Some(time), events, ..Default::default()
            }, |ui| {
                let response = ui.button("Synthetic stop");
                center = response.rect.center();
                let clicked = response.clicked_by(egui::PointerButton::Primary);
                let double_clicked = response.double_clicked();
                let result = activate_reviewed_stop(ui, &response, ticket, double);
                if result.is_some() {
                    assert_eq!(activate_reviewed_stop(ui, &response, ticket, double), None,
                        "same response must not authorize twice");
                }
                observed = (clicked, double_clicked, result);
            });
            output.textures_delta.clear();
            observed
        };
        assert_eq!(frame(101, None), (false, false, None));
        assert_eq!(frame(101, None), (false, false, None));
        check(&mut frame);
    }

    #[test]
    fn reviewed_stop_real_click_does_not_reenter_input_lock_or_adopt_new_ticket() {
        with_real_response(false, |frame| {
            assert_eq!(frame(101, Some(true)), (false, false, None));
            let (clicked, _, result) = frame(102, Some(false));
            assert!(clicked, "must exercise an actual egui CLICKED response");
            assert_eq!(result, None, "a changed review is not the pressed review");
            assert_eq!(frame(102, Some(true)).2, None);
            let (clicked, _, result) = frame(102, Some(false));
            assert!(clicked);
            assert_eq!(result, Some(102));
            assert_eq!(frame(102, None).2, None);
        });
    }

    #[test]
    fn reviewed_stop_real_double_click_preserves_two_click_gate() {
        with_real_response(true, |frame| {
            assert_eq!(frame(101, Some(true)), (false, false, None));
            assert_eq!(frame(101, Some(false)), (true, false, None));
            assert_eq!(frame(101, Some(true)), (false, false, None));
            assert_eq!(frame(101, Some(false)), (true, true, Some(101)));
            assert_eq!(frame(101, None).2, None);
        });
    }

    fn idle() -> StopInput { StopInput::default() }

    fn down() -> StopInput {
        StopInput { pressed: true, down: true, on_target: true, ..idle() }
    }

    fn release(double_clicked: bool) -> StopInput {
        StopInput { released: true, clicked: true, double_clicked, ..idle() }
    }

    #[test]
    fn holds_only_the_original_review_across_press_release() {
        let mut s = StopPresentation::empty();
        assert_eq!(s.observe(1, Some(101), idle(), false), None);
        assert_eq!(s.observe(2, Some(101), down(), false), None);
        assert_eq!(s.observe(3, Some(102), StopInput { down: true, ..idle() }, false), None);
        // Same AppID can have a new route during the held press.
        assert_eq!(s.observe(4, Some(102), release(false), false), None);
        assert_eq!(s.observe(5, Some(102), down(), false), None);
        assert_eq!(s.observe(6, Some(102), release(false), false), Some(102));
        assert_eq!(s.observe(6, Some(102), release(false), false), None);
    }

    #[test]
    fn an_unavailable_or_unpainted_ticket_cannot_be_rearmed_by_late_release() {
        let mut s = StopPresentation::empty();
        s.observe(1, Some(1), idle(), false);
        s.observe(2, Some(1), down(), false);
        s.observe(3, None, idle(), false);
        s.observe(4, Some(1), StopInput { down: true, ..idle() }, false);
        assert_eq!(s.observe(5, Some(1), release(false), false), None);
        s.observe(6, Some(1), down(), false);
        assert_eq!(s.observe(8, Some(1), release(false), false), None);
    }

    #[test]
    fn compact_double_click_does_not_inherit_first_click_from_a_different_route() {
        let mut s = StopPresentation::empty();
        s.observe(1, Some(1), idle(), true);
        s.observe(2, Some(1), down(), true);
        assert_eq!(s.observe(3, Some(1), release(false), true), None);
        s.observe(4, Some(2), idle(), true);
        s.observe(5, Some(2), down(), true);
        assert_eq!(s.observe(6, Some(2), release(true), true), None);
        s.observe(7, Some(2), down(), true);
        assert_eq!(s.observe(8, Some(2), release(true), true), Some(2));
    }

    #[test]
    fn a_menu_opened_for_a_missing_or_retired_route_cannot_acquire_its_replacement() {
        let mut popup = None;
        assert_eq!(observe_stop_popup(&mut popup, 1, None), None);
        assert_eq!(observe_stop_popup(&mut popup, 2, Some(1)), None);
        popup = None; // Reopen for the now-visible route.
        assert_eq!(observe_stop_popup(&mut popup, 3, Some(1)), Some(1));
        assert_eq!(observe_stop_popup(&mut popup, 4, Some(2)), None);
        assert_eq!(observe_stop_popup(&mut popup, 5, Some(2)), None);
        assert_eq!(observe_stop_popup(&mut popup, 7, Some(2)), Some(2));
    }

    #[test]
    fn accessibility_activation_requires_the_same_visible_presented_route() {
        let mut s = StopPresentation::empty();
        let key = StopInput { clicked: true, ..idle() };
        assert_eq!(s.observe(1, Some(1), key, false), None);
        assert_eq!(s.observe(2, Some(2), key, false), None);
        assert_eq!(s.observe(3, Some(2), StopInput { repeating_key: true, ..key }, false), None);
        assert_eq!(s.observe(4, Some(2), key, false), Some(2));
        assert_eq!(s.observe(4, Some(2), key, false), None);
    }
}

#[derive(Clone, Copy)]
enum MenuAct {
    Play,
    Stop(LibraryStop),
    Install,
    PauseDownload,
    ResumeDownload,
    CancelDownload,
    Favorite,
    Hide,
    Shortcut,
    Browse,
    #[cfg(not(windows))]
    BrowsePrefix,
    Verify,
    Move,
    Backup,
    Restore,
    Uninstall,
    Store,
    Help,
    Properties,
    ToggleCollection(usize),
    NewCollection,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Installed,
    Playing,
    Favorites,
    Collection(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CollectionsView {
    /// "Your Collections" overview grid with "+ Create a new collection" + collection cards.
    Overview,
    /// Managing one collection (index into `Library::collections`), with drag-and-drop.
    Detail(usize),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Device(Option<usize>),
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Sort {
    #[default]
    Name,
    Recent,
    Playtime,
    Size,
}

/// One lookup table for this list pass. Never consult a different account's games.
struct ListHistory<'a> {
    state: &'a client::State,
    owns_local: bool,
    games: HashMap<AppId, Option<&'a model::PlayerGame>>,
}

impl<'a> ListHistory<'a> {
    fn new(state: &'a client::State, accounts: &[model::LocalAccount], needed: bool) -> Self {
        let mut games = HashMap::new();
        if needed && state.steam_id != 0
            && let Some(Ok(rows)) = state.player_games.get(&state.steam_id)
        {
            games.reserve(rows.len());
            for row in rows {
                games.entry(row.app_id).and_modify(|entry| *entry = None).or_insert(Some(row));
            }
        }
        Self { state, owns_local: crate::offline_ui::owns_local_history(state, accounts), games }
    }

    fn get(&self, entry: &Entry<'_>) -> crate::offline_ui::PlayHistory {
        crate::offline_ui::indexed_play_history(
            self.state, entry.app_id, entry.installed.filter(|_| self.owns_local),
            self.games.get(&entry.app_id).copied().flatten(),
        )
    }

    fn sort(&self, items: &mut [Entry<'_>], mode: Sort) {
        sort::sort_slice(items, mode.into(), |e| {
            let mut key = sort::SortKey::from_local(e.app_id, e.name, e.installed, false);
            if matches!(mode, Sort::Recent | Sort::Playtime) {
                let history = self.get(e);
                key.last_played = history.last;
                key.playtime_minutes = history.minutes;
            }
            key
        });
    }
}

impl From<Sort> for sort::SortMode {
    fn from(value: Sort) -> Self {
        match value {
            Sort::Name => Self::Alphabetical,
            Sort::Recent => Self::RecentlyPlayed,
            Sort::Playtime => Self::Playtime,
            Sort::Size => Self::DiskSize,
        }
    }
}

/// Where a game's install stands: one answer used by the list, the game
/// page, the right-click menu and Properties, so they always agree.
#[derive(Clone)]
pub(crate) enum Setup {
    NotInstalled,
    Queued,
    Downloading(model::DownloadStatus),
    Installed,
}

/// A game's main button, see [`Library::main_action`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MainAction {
    Play,
    Running,
    Update,
    Install,
    Syncing,
    Preparing,
    Moving(f32),
    BackingUp(f32),
    Queued,
    Uninstalling,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Finishing,
    /// Downloading or verifying.
    Busy { fraction: f32, verifying: bool, paused: bool },
    /// Download is on hold (paused / paused-failed) or failed in Downloads.
    DownloadIssue { paused: bool, failed: bool },
    /// Detail-only navigation: an app-level pending operation blocks another
    /// Update, but does not attest to a specific installation or progress.
    ViewPendingDownloads,
    /// Detail-only readout of scoped independent integrity work. Never a
    /// download, copy percentage, launch, or cancellation action.
    IntegrityVerification,
    /// Not owned: only the store page.
    StorePage,
}

fn is_cancelled_download_error(error: Option<&str>) -> bool {
    error.map(str::trim).is_some_and(|s| {
        s.eq_ignore_ascii_case("cancelled")
            || s.eq_ignore_ascii_case("canceled")
            || s.eq_ignore_ascii_case("download canceled.")
            || s.eq_ignore_ascii_case("download cancelled.")
    })
}

/// Returns `true` when `s` appears to embed a raw host filesystem path
/// (Unix `/home/...`, `/run/media/...`, Windows `C:\...`, or UNC `\\...`).
pub(crate) fn contains_raw_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'/' {
            let prev_delim = i == 0
                || matches!(
                    bytes[i - 1],
                    b' ' | b'\t' | b'\n' | b'\r' | b'(' | b'[' | b'"' | b'\'' | b':' | b'=' | b'`'
                );
            let next_path_char = bytes
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'~'));
            if prev_delim && next_path_char {
                return true;
            }
        } else if b == b'\\' {
            if bytes
                .get(i + 1)
                .is_some_and(|c| *c == b'\\' || c.is_ascii_alphanumeric() || *c == b'.')
            {
                return true;
            }
        } else if b == b':' && i >= 1 && bytes[i - 1].is_ascii_alphabetic() {
            if bytes.get(i + 1).is_some_and(|c| matches!(c, b'\\' | b'/'))
                && (i == 1 || !bytes[i - 2].is_ascii_alphanumeric())
            {
                return true;
            }
        }
    }
    false
}

fn shortcut_redaction_category(error:&str)->&'static str {
    if error.contains("://") {"url"} else if contains_raw_path(error) {"path"} else {"other"}
}
pub(crate) fn format_shortcut_error(error: &str) -> String {
    let trimmed = error.trim();
    if trimmed.is_empty() {
        return t!("Shortcut launch failed. Check the program path and permissions.").into();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "program file unavailable" || lower.starts_with("program file unavailable:") {
        t!("Program not found. Reconnect the drive or edit the program path in Aurora’s desktop library.").into()
    } else if lower == "working directory not found" || lower.starts_with("working directory not found:") {
        t!("Start folder not found. Reconnect the drive or edit the start folder in Aurora’s desktop library.").into()
    } else if lower.starts_with("couldn't create the proton prefix:") {
        t!("Could not create the Proton environment. Check free space and write access.").into()
    } else if trimmed == "Windows games need a Steam install for Proton" {
        t!("The Steam library used for Proton is unavailable. Check the library folder.").into()
    } else if trimmed == "No Proton is installed. Install one in Steam (Library → Tools → Proton)." {
        t!("No compatible Proton installation was found. Check the library drive and installed tools.").into()
    } else if trimmed == "no data folder" {
        t!("Could not find Aurora’s data folder. Check access to your home folder.").into()
    } else if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("eperm")
        || lower.contains("access is denied")
    {
        t!("File permission denied. Check folder access rights.").into()
    } else if lower.contains("timed out") || lower.contains("timeout") || lower.contains("etimedout") {
        t!("request timed out").into()
    } else if lower.contains("read-only file system") || lower.contains("erofs") {
        t!("This drive is read-only").into()
    } else if lower.contains("no space left") || lower.contains("enospc") || lower.contains("disk full") {
        t!("This drive is full").into()
    } else if lower.contains("exec format error")
        || lower.contains("enoexec")
        || lower.contains("is a directory")
        || lower.contains("eisdir")
        || lower.contains("not a directory")
        || lower.contains("enotdir")
        || lower.starts_with("couldn't start ")
        || lower.contains("failed to spawn")
        || lower.contains("no such file")
        || lower.contains("enoent")
        || lower.contains("cannot find the file")
        || lower.contains("cannot find the path")
    {
        t!("Shortcut launch failed. Check the program path and permissions.").into()
    } else if contains_raw_path(trimmed) || trimmed.contains("://") {
        tracing::warn!(category = shortcut_redaction_category(trimmed), "Redacted shortcut error");
        t!("Shortcut launch failed. Check the program path and permissions.").into()
    } else {
        i18n::tr_dyn(trimmed)
    }
}

pub(crate) fn format_generic_io_error(error: &str) -> String {
    format_known_io_or(error, |trimmed| {
        if contains_raw_path(trimmed) || trimmed.contains("://") {
            tracing::warn!("Redacted raw path from IO error");
            t!("Check your connection, game access and pending file operations.").into()
        } else {
            i18n::tr_dyn(trimmed)
        }
    })
}

/// Download summaries can provide a private fallback without losing the
/// classification of known disk/permission/network errors.
pub(super) fn format_known_io_or(error: &str, unknown: impl FnOnce(&str) -> String) -> String {
    let trimmed = error.trim();
    if trimmed.is_empty() {
        return t!("Something went wrong").into();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("eperm")
        || lower.contains("access is denied")
    {
        t!("File permission denied. Check folder access rights.").into()
    } else if lower.contains("read-only file system") || lower.contains("erofs") {
        t!("This drive is read-only").into()
    } else if lower.contains("no space left") || lower.contains("enospc") || lower.contains("disk full") {
        t!("This drive is full").into()
    } else if lower.contains("timed out") || lower.contains("timeout") || lower.contains("etimedout") {
        t!("request timed out").into()
    } else if lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("network is unreachable")
        || lower.contains("host unreachable")
        || lower.contains("econnrefused")
        || lower.contains("econnreset")
        || lower.contains("dns error")
        || lower.contains("lookup address")
    {
        t!("Connection error").into()
    } else if lower.contains("program file unavailable")
        || lower.contains("working directory not found")
        || lower.contains("no such file")
        || lower.contains("enoent")
        || lower.contains("cannot find the file")
        || lower.contains("cannot find the path")
        || lower.contains("is a directory")
        || lower.contains("eisdir")
        || lower.contains("not a directory")
        || lower.contains("enotdir")
    {
        t!("The selected storage device is unavailable.").into()
    } else {
        unknown(trimmed)
    }
}

// Desktop shortcuts can reach launch_or_notice without passing the main button.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn offline_update_required(online: bool, local: &local::LocalState, id: AppId, dir: &std::path::Path) -> bool {
    !online && local.installations.iter().chain(&local.games).any(|game| {
        game.app_id == id && game.install_dir == dir && game.state == model::InstallState::UpdateRequired
    })
}

// A cached branch mismatch is advisory when downloads cannot run. Keep
// mandatory manifest updates and the session's launch checks intact.
fn update_blocks_play(state: &client::State, game: &InstalledGame, available: impl FnOnce() -> bool) -> bool {
    if client::STANDALONE_ARM && !state.online()
        && state.phase == client::state::Phase::LoggedIn && state.steam_id != 0 && state.account != "demo"
        && game.state == model::InstallState::Installed
        && state.apps.as_ref().and_then(|apps| apps.get(&game.app_id)).is_some_and(|app| !app.is_dlc())
    {
        return false;
    }
    available()
}

/// Read-only evidence for the requested installation; AppID is not a copy ID.
/// Without a selected installed copy, keep the existing app-level install view.
pub(crate) fn download_status_for_copy<'a>(
    state: &'a client::State,
    id: AppId,
    copy: Option<&InstalledGame>,
) -> Option<&'a model::DownloadStatus> {
    state.downloads.get(&id).filter(|d| {
        d.app_id == id
            && copy.is_none_or(|game| {
                client::family::viewer(state).is_some()
                    && game.app_id == id
                    && d.install_dir.as_ref() == Some(&game.install_dir)
            })
    })
}

fn queued_download_for_copy(
    state: &client::State,
    id: AppId,
    copy: Option<&InstalledGame>,
) -> bool {
    state.download_queue.contains(&id)
        && (copy.is_none()
            || download_status_for_copy(state, id, copy)
                .is_some_and(|d| d.phase == model::DownloadPhase::Queued))
}

pub(crate) fn download_action_for_copy(
    state: &client::State,
    id: AppId,
    copy: Option<&InstalledGame>,
) -> Option<MainAction> {
    use model::DownloadPhase;
    let status = download_status_for_copy(state, id, copy);
    if let Some(d) = status.filter(|d| !matches!(d.phase, DownloadPhase::Done | DownloadPhase::Failed)) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if d.phase == DownloadPhase::Finishing {
            return Some(MainAction::Finishing);
        }
        return Some(MainAction::Busy {
            fraction: d.fraction(),
            verifying: d.verifying(),
            paused: d.paused,
        });
    }
    if queued_download_for_copy(state, id, copy) {
        return Some(MainAction::Queued);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use client::download::held::Reason;
        let mut same_copy = state.held.rows.iter().filter(|row| {
            let req = &row.request;
            req.app_id == id
                && copy.is_none_or(|game| {
                    client::family::viewer(state).is_some()
                        && game.app_id == id
                        && req.library == game.library
                        && req.target.as_ref().is_some_and(|target| {
                            req.library.join("steamapps/common").join(target.folder()) == game.install_dir
                        })
                })
        });
        if let Some(row) = same_copy.next().filter(|_| same_copy.next().is_none()) {
            return Some(match &row.reason {
                Reason::Saved => MainAction::Queued,
                Reason::Paused => MainAction::DownloadIssue { paused: true, failed: false },
                Reason::PausedFailure(_) => MainAction::DownloadIssue { paused: true, failed: true },
                _ => MainAction::DownloadIssue { paused: false, failed: true },
            });
        }
        // The legacy pause marker carries neither an installation nor a job.
        if copy.is_none() && state.held.paused.as_ref().is_some_and(|(app, _)| *app == id) {
            return Some(MainAction::DownloadIssue { paused: true, failed: true });
        }
    }
    status
        .filter(|d| d.phase == DownloadPhase::Failed && !is_cancelled_download_error(d.error.as_deref()))
        .map(|d| MainAction::DownloadIssue { paused: d.paused, failed: true })
}

/// Keep app admission separate from the copy-specific transfer view. This
/// is only a presentation fallback for an Update that the existing native
/// pending_change gate will reject; it never manufactures a queued copy.
pub(crate) fn detail_pending_update(
    state: &client::State, id: AppId, copy: Option<&InstalledGame>, action: MainAction,
) -> MainAction {
    if action != MainAction::Update || id == 0 || copy.is_none_or(|copy| copy.app_id != id)
        || state.launch_epoch == 0 || crate::offline_ui::session_owner(state).is_none()
        || download_action_for_copy(state, id, copy).is_some()
    {
        return action;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let pending = pending_change(state, id);
    // Windows unit tests exercise the portable queue/phase part of the
    // native predicate without synthesizing the ARM-only held worker.
    #[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    let pending = pending_change_facts(id, false, state.download_queue.contains(&id),
        state.downloads.get(&id), None);
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    let pending = false;
    if pending { MainAction::ViewPendingDownloads } else { action }
}

/// A matching terminal receipt is still identity evidence for a subsequent
/// Play press. Retain its worker/active bit in the detail presentation stamp.
pub(crate) fn detail_integrity_stamp(state: &client::State, id: AppId) -> Option<(u64, bool)> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let owner = crate::offline_ui::session_owner(state)?;
        if id == 0 || owner == 0 || state.launch_epoch == 0 { return None; }
        let snapshot = state.integrity_verifies.get(&id)?;
        (snapshot.ticket.app_id() == id && snapshot.ticket.matches_context(owner, state.launch_epoch))
            .then(|| (snapshot.ticket.worker(), snapshot.phase.active()))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (state, id); None }
}

fn project_detail_integrity_action(action: MainAction, installed: bool, current_active: bool) -> MainAction {
    if installed && current_active && matches!(action, MainAction::Play | MainAction::Update | MainAction::ViewPendingDownloads) {
        MainAction::IntegrityVerification
    } else {
        action
    }
}

/// The primary controls only show a cloud wait for an authenticated, current
/// begin for this app. The legacy busy latch can precede its login epoch;
/// launch admission and cloud mutation guards are separate.
pub(crate) fn shows_current_cloud_sync(state: &client::State, id: AppId) -> bool {
    state.current_cloud_presentation(id) == Some(client::state::CurrentCloudPresentation::Syncing)
}

fn installed_action(state: &client::State, game: &InstalledGame, available: impl FnOnce() -> bool) -> MainAction {
    let id = game.app_id;
    if state.playing == Some(id) {
        MainAction::Running
    } else if state.launching == Some(id) {
        MainAction::Preparing
    } else if update_blocks_play(state, game, available) {
        MainAction::Update
    } else if shows_current_cloud_sync(state, id) {
        MainAction::Syncing
    } else {
        MainAction::Play
    }
}

/// Negative-only launch gate. `inspect` revalidates the current viewer, family
/// catalogue/connection generation and per-app running report on every call.
/// Never treat missing observations as occupied or authorize a substitute copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FamilyLaunchBlock {
    AllCopiesInUse,
    PreferredLenderBusy,
}

pub(crate) fn family_launch_block(state: &client::State, id: AppId) -> Option<FamilyLaunchBlock> {
    use client::family::LenderConflict;
    match client::family::inspect(state, id).conflict()? {
        LenderConflict::AllCopiesInUse { .. } => Some(FamilyLaunchBlock::AllCopiesInUse),
        LenderConflict::PreferredLenderBusy { .. } => Some(FamilyLaunchBlock::PreferredLenderBusy),
    }
}

/// A held cloud continuation must use the same currently known family-copy
/// negative gate as a fresh launch. Missing family observations do not choose
/// another lender, and a manual save review is not a game launch.
pub(crate) fn family_cloud_resume_block(state: &client::State, scope: Option<client::LaunchScope>) -> Option<FamilyLaunchBlock> {
    let scope = scope?;
    if scope.owner != state.steam_id || scope.login_epoch != state.launch_epoch
        || scope.phase != client::LaunchPhase::Cloud
        || !state.matches_applied_launch_outcome(&scope, &client::LaunchOutcome::HeldCloudReview)
    {
        return None;
    }
    family_launch_block(state, scope.app_id)
}

impl FamilyLaunchBlock {
    pub(crate) fn notice(self) -> String {
        match self {
            Self::AllCopiesInUse => t!("All family copies in use").into(),
            Self::PreferredLenderBusy => format!("{} · {}", t!("Preferred copy in use"), t!("View copies")),
        }
    }

    /// The final launch gate retains a negative fact even when the shorter
    /// display lifetime expires. Attribute a copy only from fresh, verified
    /// same-viewer occupancy; do not change the gate or cloud continuation.
    pub(crate) fn final_launch_reason(self, state: &client::State, id: AppId) -> &'static str {
        use client::family;
        let viewer = family::family_guard_scope(state)
            .filter(family::FamilyGuardScope::has_connection_identity)
            .and_then(|_| family::viewer(state));
        let status = family::inspect(state, id);
        let occupancy = viewer.and_then(|_| family::copy_occupancy(state,id));
        final_launch_copy_title(self, viewer, &status, occupancy.as_ref())
    }

    fn final_launch_notice(self, state: &client::State, id: AppId) -> String {
        let title = self.final_launch_reason(state, id);
        if title == t!("All family copies in use") {
            // Keep the verified full-pool warning unchanged.
            return title.into();
        }
        // A toast has no action button. Give the actual existing navigation
        // destination as a breadcrumb, not a non-functional "View copies".
        format!("{title} · {} → {}", t!("Library"), t!("Game details"))
    }
}

fn final_launch_copy_title(block: FamilyLaunchBlock, viewer: Option<SteamId>,
    status: &client::family::AppFamilyStatus, occupancy: Option<&client::family::CopyOccupancy>,
) -> &'static str {
    use client::family::{CopySource,LenderConflict,Ownership};
    let unknown=t!("Copy availability unknown");
    let (Some(me),Some(occupancy),Some(conflict)) = (
        viewer.filter(|&id|id!=0),occupancy,status.conflict()) else {return unknown;};
    match (block,conflict) {
        (FamilyLaunchBlock::AllCopiesInUse,
            LenderConflict::AllCopiesInUse{active_players,total_copies,..})
            if *total_copies>0 && active_players.len()==*total_copies
                && occupancy.in_use_by_others()==*total_copies => t!("All family copies in use"),
        (FamilyLaunchBlock::PreferredLenderBusy,
            LenderConflict::PreferredLenderBusy{lender,active_player,free_copies,total_copies})
            if *lender!=0 && *active_player!=0 && *active_player!=me
                && *free_copies>0 && *free_copies<*total_copies
                && occupancy.in_use_by_others()==total_copies-free_copies
                && occupancy.reported_holder(*lender)==Some(*active_player)
        => match &status.ownership {
            // A directly owned app requires the viewer's own copy even if
            // different catalogue preferred-source metadata is present.
            Ownership::Owned{family_copies,..}
                if *lender==me && family_copies==total_copies => t!("Your copy is in use"),
            // Preferred is a real explicit borrowed selection, not simply a
            // favourite, available alternate, or sole catalogue lender.
            Ownership::Borrowed{lender:Some(selected),owners,preferred_selected:true}
                if *lender!=me && selected==lender && !owners.contains(&me)
                    && owners.contains(lender) && owners.len()==*total_copies
                    && occupancy.matches_owners(owners)
                    && status.source==CopySource::Preferred(*lender) => t!("Preferred copy in use"),
            _=>unknown,
        },
        _=>unknown,
    }
}

pub(crate) fn setup_state(ctx: &Ctx, id: AppId, installed: bool) -> Setup {
    if let Some(d) = ctx.state.downloads.get(&id).filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)) {
        return Setup::Downloading(d.clone());
    }
    if ctx.state.download_queue.contains(&id) {
        return Setup::Queued;
    }
    if installed { Setup::Installed } else { Setup::NotInstalled }
}

pub type SharedLibraryLayout = Arc<Mutex<Vec<themes::Node>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PropertyHiddenReview {
    pub owner: SteamId,
    pub login: u64,
    pub app: AppId,
    pub revision: u64,
    pub hidden: bool,
    pub writable: bool,
}

/// Shared by the hidden list and its action, so neither can cross a sign-in.
mod managed_hidden_policy {
    pub(super) fn same_owner(owner: u64, live: u64, account: Option<u64>, snapshot: Option<u64>) -> bool {
        owner != 0 && owner == live && account == Some(owner) && snapshot == Some(owner)
    }

    pub(super) fn remove(allowed: bool, hidden: &mut std::collections::BTreeSet<u32>, id: u32) -> bool {
        allowed && id != 0 && hidden.remove(&id)
    }

    // An old release or repeated request is never interpreted as a toggle.
    pub(super) fn compare_set(allowed: bool, hidden: &mut std::collections::BTreeSet<u32>,
        id: u32, expected: bool, desired: bool) -> bool
    {
        if !allowed || id == 0 || expected == desired || hidden.contains(&id) != expected {
            return false;
        }
        let changed = if desired { hidden.insert(id) } else { hidden.remove(&id) };
        changed && hidden.contains(&id) == desired
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn w183_hidden_manager_rejects_zero_stale_and_unloaded_snapshots() {
            assert!(same_owner(7, 7, Some(7), Some(7)));
            for (owner, live, account, snapshot) in [
                (0, 0, Some(0), Some(0)), (7, 8, Some(7), Some(7)),
                (7, 7, Some(8), Some(7)), (7, 7, Some(7), Some(8)),
                (7, 7, None, Some(7)), (7, 7, Some(7), None),
            ] {
                assert!(!same_owner(owner, live, account, snapshot));
            }
        }

        #[test]
        fn w52_hidden_property_compare_rejects_stale_and_duplicate_edges() {
            let mut hidden = [20].into_iter().collect();
            assert!(!compare_set(false,&mut hidden,10,false,true));
            assert!(!compare_set(true,&mut hidden,0,false,true));
            assert!(compare_set(true,&mut hidden,10,false,true));
            assert!(!compare_set(true,&mut hidden,10,false,true));
            assert!(!compare_set(true,&mut hidden,10,true,true));
            assert!(compare_set(true,&mut hidden,10,true,false));
            assert!(!compare_set(true,&mut hidden,10,true,false));
            assert_eq!(hidden,[20].into_iter().collect());
        }

        #[test]
        fn w183_hidden_restore_only_removes_requested_game_once() {
            let mut hidden = [10, 20].into_iter().collect();
            assert!(!remove(false, &mut hidden, 10));
            assert!(!remove(true, &mut hidden, 0));
            assert!(!remove(true, &mut hidden, 99));
            assert!(remove(true, &mut hidden, 10));
            assert!(!remove(true, &mut hidden, 10));
            assert_eq!(hidden, [20].into_iter().collect());
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, PartialEq, Eq)]
struct QaVerifyCopy {
    owner: model::SteamId,
    root: PathBuf,
    library: PathBuf,
    dir: PathBuf,
    updated: Option<u64>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl QaVerifyCopy {
    fn current(account: Option<u64>, ctx: &Ctx, game: &InstalledGame) -> Option<Self> {
        if game.app_id != 3029110 || !client::session::qa_verify::enabled()
            || std::env::var_os("AURORA_QA_PRESENT").as_deref() != Some(std::ffi::OsStr::new("1"))
            || !ctx.local.incomplete_scans.is_empty() { return None; }
        let owner = client::family::viewer(ctx.state)?;
        if account != Some(owner) || !ctx.state.apps.as_ref()?.get(&game.app_id).is_some_and(|a| a.app_id == game.app_id && !a.is_dlc())
            || !matches!(game.state, model::InstallState::Installed) { return None; }
        // A Tool catalog entry or an installed directory does not prove personal ownership.
        let personal = ctx.state.player_games.get(&owner).is_some_and(|v| v.as_ref().is_ok_and(|games| games.iter().any(|g| g.app_id == game.app_id)));
        if !personal && !matches!(client::family::inspect(ctx.state, game.app_id).ownership,
            client::family::Ownership::Owned { .. } | client::family::Ownership::Excluded { owned_by_viewer: true }) { return None; }
        let mut copies = ctx.local.installations.iter().filter(|g| g.app_id == game.app_id);
        let only = copies.next()?;
        if copies.next().is_some() || only.library != game.library || only.install_dir != game.install_dir
            || only.last_updated != game.last_updated || !matches!(only.state, model::InstallState::Installed)
            || !ctx.local.libraries.contains(&game.library) { return None; }
        Some(Self { owner, root: ctx.local.steam_root.clone(), library: game.library.clone(),
            dir: game.install_dir.clone(), updated: game.last_updated })
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct QaRequestSlot<T,C>(Option<(T,C)>);
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl<T,C> Default for QaRequestSlot<T,C> { fn default() -> Self { Self(None) } }
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl<T: Copy + PartialEq,C> QaRequestSlot<T,C> {
    fn start(&mut self, token: T, scope: C) { self.0 = Some((token, scope)); }
    fn retire(&mut self) { self.0 = None; }
    fn consume(&mut self, token: Option<T>) -> Option<C> {
        if token.is_none() || self.0.as_ref().map(|(t,_)| *t) != token { return None; }
        self.0.take().map(|(_,scope)| scope)
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type QaCheckRequest = QaRequestSlot<client::VerifyQaRequest,QaVerifyCopy>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct AppliedReport<T = client::VerifyQaRequest> {
    report: VerifyReport,
    // The receipt cannot outlive clear/remove/replace of this exact report.
    qa_check: Option<(QaVerifyCopy, T)>,
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl<T: Copy + PartialEq> QaRequestSlot<T, QaVerifyCopy> {
    fn invalidate(&mut self, id: AppId, reports: &mut HashMap<AppId, AppliedReport<T>>) {
        if id != 3029110 { return; }
        self.retire();
        if let Some(r) = reports.get_mut(&id) { r.qa_check = None; }
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl std::ops::Deref for AppliedReport {
    type Target = VerifyReport;
    fn deref(&self) -> &VerifyReport { &self.report }
}
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
type AppliedReport = VerifyReport;

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod w124_verify_lifetime {
    use super::*;
    #[test]
    fn scope_cleared_on_target_invalidation_and_report_replacement_only() {
        let id = 3029110;
        let scope = QaVerifyCopy { owner: 9, root: "/primary".into(), library: "/primary".into(),
            dir: "/primary/steamapps/common/fixture".into(), updated: Some(17) };
        // Use the real invalidation path with an opaque surrogate for the
        // client-issued token. No test-only token constructor in the client API.
        let mut slot = QaRequestSlot::default();
        let mut reports = HashMap::new();
        let row = || AppliedReport { report: VerifyReport::default(), qa_check: Some((scope.clone(), 2u64)) };
        reports.insert(id, row());
        slot.start(2, scope.clone());
        slot.invalidate(1, &mut reports);
        assert_eq!(reports[&id].qa_check.as_ref().map(|(_, s)| *s), Some(2));
        assert!(slot.0.is_some());
        slot.invalidate(id, &mut reports);
        assert!(reports[&id].qa_check.is_none());
        assert!(slot.0.is_none());
        assert!(slot.consume(Some(2)).is_none());
        slot.start(3, scope.clone());
        assert!(slot.consume(Some(3)) == Some(scope.clone()));
        slot.start(4, scope.clone());
        slot.start(5, scope.clone());
        assert!(slot.consume(None).is_none());
        assert!(slot.consume(Some(4)).is_none());
        assert!(slot.consume(Some(5)) == Some(scope.clone()));
        reports.insert(id, row());
        reports.insert(id, AppliedReport { report: VerifyReport::default(), qa_check: None });
        assert!(reports[&id].qa_check.is_none());
        assert!(Library::default().game_manage_snapshot(id).qa_verify_seq.is_none());
    }

    #[test]
    fn w124_exact_request_recovery_and_stale_generation_never_consume_new_scope() {
        let mut slot = QaRequestSlot::<u64, u64>::default();
        slot.start(1, 9);
        slot.retire(); // logout, copy change, or unrelated verification
        slot.start(2, 9); // same account revisiting after lost old completion
        assert_eq!(slot.consume(None), None); // alternate entry has no token
        assert_eq!(slot.consume(Some(1)), None);
        assert_eq!(slot.consume(Some(2)), Some(9));
        assert_eq!(slot.consume(Some(2)), None);
        slot.start(3, 10);
        slot.start(4, 10);
        assert_eq!(slot.consume(Some(3)), None);
        assert_eq!(slot.consume(Some(4)), Some(10));
        let mut lib = Library::default();
        lib.reports.insert(3029110,AppliedReport {report: VerifyReport::default(),qa_check:None});
        lib.invalidate_qa_check(3029110);
        assert!(lib.game_manage_snapshot(3029110).qa_verify_seq.is_none());
    }

}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) mod shortcut_launch_history {
    use super::{Library, ResolvedShortcutLaunch, ShortcutPrefixChoice, SteamId};
    use client::collections::member_identity::{Member, ShortcutSource};
    use egui::Id;
    use local::shortcuts::launch_history::{Definition, Identity, Source};
    use sha2::{Digest, Sha256};
    use std::collections::{HashMap, HashSet};

    #[derive(Clone, PartialEq, Eq)]
    pub(crate) struct Entity {
        pub(crate) id: Identity,
        app_id: u32,
        plugin: bool,
    }

    // Use the existing stable owned catalog. No egui key, display name, raw
    // command, process id or Steam AppID alone is persisted as identity.
    pub(crate) fn entities(lib: &Library, owner: u64) -> HashMap<Id, Entity> {
        let mut map = HashMap::new();
        let mut dup_keys = HashSet::new();
        let mut seen = HashSet::new();
        let mut dup_entities = HashSet::new();
        for row in lib.collection_shortcut_members(owner) {
            let Member::Shortcut { owner: actual, app_id, source, entity } = row.member else { continue };
            if actual != owner { continue; }
            let (source, plugin) = match source {
                ShortcutSource::UserImport => (Source::UserImport, false),
                ShortcutSource::Plugin => (Source::Plugin, true),
            };
            let Some(id) = Identity::new(source, app_id, entity) else { continue };
            if !seen.insert(id.clone()) { dup_entities.insert(id.clone()); }
            if map.insert(row.key, Entity { id, app_id, plugin }).is_some() { dup_keys.insert(row.key); }
        }
        map.retain(|key, row| !dup_keys.contains(key) && !dup_entities.contains(&row.id));
        map
    }

    pub(crate) fn definition(lib: &Library, key: Id, entity: &Entity) -> Option<Definition> {
        definition_of(&lib.resolve_shortcut_launch_by_key(key)?, key, entity)
    }

    fn definition_of(target: &ResolvedShortcutLaunch, key: Id, entity: &Entity) -> Option<Definition> {
        if target.key != key || target.steam_app_id != Some(entity.app_id) || target.is_plugin != entity.plugin {
            return None;
        }
        let version = serde_json::to_vec(&(&target.exe, &target.start_dir, &target.launch_options,
            &target.compat_tool, &target.source_plugin)).ok()?;
        let mut digest = Sha256::new();
        digest.update(b"aurora.nonsteam.launch-definition.v1\0");
        digest.update(version);
        Some(digest.finalize().into())
    }

    #[derive(PartialEq, Eq)]
    pub(super) struct Target {
        entity: Entity,
        definition: Definition,
    }

    impl Target {
        pub(super) fn capture(lib: &Library, owner: SteamId, key: Id) -> Option<Self> {
            Self::capture_resolved(lib, owner, key, &lib.resolve_shortcut_launch_by_key(key)?)
        }

        pub(super) fn capture_resolved(lib: &Library, owner: SteamId, key: Id,
            resolved: &ResolvedShortcutLaunch) -> Option<Self> {
            let entity = entities(lib, owner).remove(&key)?;
            let definition = definition_of(resolved, key, &entity)?;
            Some(Self { entity, definition })
        }

        pub(super) fn matches_review(&self, review: Option<&ShortcutPrefixChoice>,
            owner: SteamId, epoch: u64, key: Id) -> bool {
            review.is_none_or(|review| {
                (review.owner, review.epoch, review.key) == (owner, epoch, key)
                    && review.history.as_ref() == Some(self)
            })
        }
    }

    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    use std::{path::PathBuf, sync::{Arc, atomic::{AtomicU64, Ordering}}, time::{SystemTime, UNIX_EPOCH}};

    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    pub(crate) static REVISION: AtomicU64 = AtomicU64::new(0);

    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn now() -> Option<u64> {
        Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs()).filter(|n| *n != 0)
    }

    // Same C12 private data root; readout must not initialize directories.
    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn root() -> Option<PathBuf> {
        let dirs = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")?;
        dirs.data_local_dir().is_absolute().then(|| dirs.data_local_dir().to_path_buf())
    }

    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn record(rt: &tokio::runtime::Handle, ui: &egui::Context, owner: SteamId,
        target: Target, login_generation: &Arc<AtomicU64>) {
        use local::shortcuts::launch_history::Book;
        if client::store::preview_root().is_some() { return; }
        let (Some(root), Some(unix)) = (root(), now()) else { return };
        let stamp = login_generation.load(Ordering::Acquire);
        let login = Arc::downgrade(login_generation);
        let ui = ui.clone();
        rt.spawn_blocking(move || {
            let still_signed_in = || login.upgrade().is_some_and(|g| g.load(Ordering::Acquire) == stamp);
            if !still_signed_in() || client::store::local_data_dir() != root || !still_signed_in() {
                return;
            }
            match Book::record_confirmed(&root, owner, target.entity.id, target.definition, unix) {
                Ok(()) => {
                    REVISION.fetch_add(1, Ordering::Release);
                    ui.request_repaint();
                }
                Err(error) => tracing::warn!(kind = ?error.kind(), "Could not save local non-Steam launch history"),
            }
        });
    }
}

struct ShortcutPrefixChoice {
    owner: SteamId,
    epoch: u64,
    key: egui::Id,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    history: Option<shortcut_launch_history::Target>,
}

/// Opaque read-only presentation identity; never authorizes cloud actions.
#[derive(Clone)]
pub(crate) struct InitialCloudConflictKey {
    owner: SteamId,
    epoch: u64,
    app: AppId,
    turn: u64,
    read: u64,
    review: Arc<()>,
}

impl InitialCloudConflictKey {
    pub(crate) fn current(
        state: &client::State, owner: SteamId, epoch: u64,
        app: AppId, read: u64, review: &Arc<()>,
    ) -> Option<Self> {
        use client::state::CurrentCloudPresentation::Conflict;
        if owner == 0 || epoch == 0 || app == 0 || read == 0
            || owner != state.steam_id || epoch != state.launch_epoch
            || state.account == "demo"
            || state.current_cloud_presentation(app) != Some(Conflict)
        {
            return None;
        }
        let stamp = state.cloud_readout_stamp(app)?;
        let report = state.cloud.get(&app)?;
        if stamp.owner != owner || stamp.epoch != epoch || stamp.app_id != app
            || stamp.turn == 0 || stamp.quota_read != read || !stamp.quota_finished
            || report.finished == 0 || report.uploaded != 0 || report.downloaded != 0
            || report.review_changed || !report.errors.is_empty() || report.conflicts.is_empty()
            || !report.review.as_ref().is_some_and(|token| Arc::ptr_eq(token, review))
            || crate::bigpicture::cloud_conflict::verified_origin(state, report) != Some(None)
        {
            return None;
        }
        Some(Self { owner, epoch, app, turn: stamp.turn, read, review: review.clone() })
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        (self.owner, self.epoch, self.app, self.turn, self.read)
            == (other.owner, other.epoch, other.app, other.turn, other.read)
            && Arc::ptr_eq(&self.review, &other.review)
    }

    fn still_current(&self, state: &client::State) -> bool {
        Self::current(state, self.owner, self.epoch, self.app, self.read, &self.review)
            .is_some_and(|current| self.same(&current))
    }
}

#[derive(Default)]
struct InitialCloudConflictNotices {
    pending: BTreeMap<AppId, InitialCloudConflictKey>,
    seen: HashMap<AppId, (SteamId, u64, u64)>,
}

impl InitialCloudConflictNotices {
    fn retire(&mut self, state: &client::State) {
        self.pending.retain(|_, key| key.still_current(state));
        self.seen.retain(|_, (owner, epoch, _)| *owner == state.steam_id
            && *epoch == state.launch_epoch);
    }

    fn observe(&mut self, state: &client::State, owner: SteamId, epoch: u64,
        app: AppId, read: u64, review: &Arc<()>,
    ) {
        self.retire(state);
        let Some(key) = InitialCloudConflictKey::current(state, owner, epoch, app, read, review)
        else { return; };
        if self.seen.insert(app, (owner, epoch, key.turn)) == Some((owner, epoch, key.turn)) {
            return;
        }
        self.pending.insert(app, key);
    }

    fn take_for_display(&mut self, state: &client::State,
        covered: Option<&InitialCloudConflictKey>,
    ) -> usize {
        if self.pending.is_empty() { return 0; }
        self.retire(state);
        // A consumed or modal-covered turn stays seen, even when its modal
        // closes. A different App or newer paired turn is not suppressed.
        std::mem::take(&mut self.pending).into_values()
            .filter(|key| !covered.is_some_and(|modal| modal.same(key)))
            .count()
    }
}

#[cfg(test)]
mod w52_initial_cloud_conflict_tests {
    use super::*;
    use client::{Event, Link, State};

    fn logged_in() -> State {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Link(Link::Online));
        state
    }

    fn conflict(app: AppId) -> model::CloudReport {
        model::CloudReport {
            app_id: app, finished: 1, review: Some(Arc::new(())),
            conflicts: vec![model::CloudConflict {
                name: "synthetic".into(), local_size: 4, local_time: 1,
                cloud_time: 2, cloud_size: 8,
            }],
            files: vec![model::CloudFile {
                name: "synthetic".into(), raw: "synthetic".into(),
                size: 8, size_reported: true, time: 2,
            }],
            ..Default::default()
        }
    }

    fn apply_check(state: &mut State, read: u64, report: &model::CloudReport) {
        let app_id = report.app_id;
        state.apply(&Event::CloudSyncing { app_id });
        state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 9, app_id, read });
        if let Some(review) = &report.review {
            state.apply(&Event::CloudReviewOrigin {
                owner: 7, epoch: 9, app_id, report: review.clone(), origin: None,
            });
        }
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        // Unknown quota is not a failed check or a missing terminal receipt.
        state.apply(&Event::CloudQuotaReadFinished { owner: 7, epoch: 9, app_id, read, limit: None });
    }

    fn observe(notices: &mut InitialCloudConflictNotices, state: &State,
        read: u64, report: &model::CloudReport)
    {
        notices.observe(state, 7, 9, report.app_id, read, report.review.as_ref().unwrap());
    }

    #[test]
    fn notice_deduplicates_each_exact_turn_and_keeps_apps_independent() {
        let mut state = logged_in();
        let mut notices = InitialCloudConflictNotices::default();
        let a = conflict(42);
        let b = conflict(43);
        apply_check(&mut state, 11, &a);
        apply_check(&mut state, 12, &b);
        // Normal untyped CloudReport is not sufficient to enqueue any notice.
        assert_eq!(notices.take_for_display(&state, None), 0);
        observe(&mut notices, &state, 11, &a);
        observe(&mut notices, &state, 11, &a);
        observe(&mut notices, &state, 12, &b);
        let a_modal = InitialCloudConflictKey::current(&state, 7, 9, 42, 11,
            a.review.as_ref().unwrap()).unwrap();
        // Foreground A suppresses only A; the background B still notifies.
        assert_eq!(notices.take_for_display(&state, Some(&a_modal)), 1);
        observe(&mut notices, &state, 11, &a);
        observe(&mut notices, &state, 12, &b);
        assert_eq!(notices.take_for_display(&state, None), 0);
        let next = conflict(42);
        apply_check(&mut state, 13, &next);
        observe(&mut notices, &state, 11, &a);
        observe(&mut notices, &state, 13, &next);
        // A former A modal cannot suppress a new A turn.
        assert_eq!(notices.take_for_display(&state, Some(&a_modal)), 1);
        observe(&mut notices, &state, 13, &next);
        assert_eq!(notices.take_for_display(&state, None), 0);
    }

    #[test]
    fn notice_rejects_wrong_identity_unknown_failure_changed_and_transfer() {
        let mut state = logged_in();
        let mut notices = InitialCloudConflictNotices::default();
        let a = conflict(42);
        apply_check(&mut state, 11, &a);
        let token = a.review.as_ref().unwrap();
        notices.observe(&state, 8, 9, 42, 11, token);
        notices.observe(&state, 7, 8, 42, 11, token);
        notices.observe(&state, 7, 9, 43, 11, token);
        notices.observe(&state, 7, 9, 42, 10, token);
        notices.observe(&state, 7, 9, 42, 11, &Arc::new(()));
        assert_eq!(notices.take_for_display(&state, None), 0);
        for (read, mutate) in [
            (12, 0), (13, 1), (14, 2), (15, 3), (16, 4), (17, 5), (18, 6)
        ] {
            let mut bad = conflict(42);
            match mutate {
                0 => bad.finished = 0,
                1 => bad.errors.push((String::new(), "fixture failure".into())),
                2 => bad.review_changed = true,
                3 => bad.uploaded = 1,
                4 => bad.downloaded = 1,
                5 => bad.conflicts.clear(),
                _ => bad.errors.push((String::new(), "Cloud operation was cancelled.".into())),
            }
            apply_check(&mut state, read, &bad);
            observe(&mut notices, &state, read, &bad);
            assert_eq!(notices.take_for_display(&state, None), 0);
        }
    }

    #[test]
    fn notice_retires_before_display_on_disconnect_switch_or_new_begin() {
        let mut state = logged_in();
        let mut notices = InitialCloudConflictNotices::default();
        let a = conflict(42);
        apply_check(&mut state, 11, &a);
        observe(&mut notices, &state, 11, &a);
        state.apply(&Event::CloudSyncing { app_id: 42 });
        assert_eq!(notices.take_for_display(&state, None), 0);
        let b = conflict(43);
        apply_check(&mut state, 12, &b);
        observe(&mut notices, &state, 12, &b);
        state.apply(&Event::Link(Link::Offline));
        assert_eq!(notices.take_for_display(&state, None), 0);
        state.apply(&Event::Link(Link::Online));
        observe(&mut notices, &state, 12, &b);
        assert_eq!(notices.take_for_display(&state, None), 0);
        let mut state = logged_in();
        let c = conflict(44);
        apply_check(&mut state, 13, &c);
        observe(&mut notices, &state, 13, &c);
        state.apply(&Event::LoggedIn { steam_id: 8, account: "other fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 8, epoch: 10 });
        state.apply(&Event::Link(Link::Online));
        assert_eq!(notices.take_for_display(&state, None), 0);
    }
}

// Reuse the existing extension tick, not another timer or ongoing scan.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AutoUpdateRules {
    owner: SteamId,
    epoch: u64,
    gate: bool,
    inherited: bool,
    window: Option<(u8, u8)>,
    per_game_revision: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct AutoUpdateSchedule {
    rules: Option<AutoUpdateRules>,
    deadline: Option<std::time::SystemTime>,
    // Changes made by the UI occur after the app's existing SetAutoDownloads
    // publication. Let one more existing tick pass through that publisher
    // before scanning, instead of sending AutoInstall to a stale actor gate.
    pending_scan: bool,
    event_requested: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl AutoUpdateSchedule {
    fn should_scan(&mut self, rules: Option<AutoUpdateRules>, now: std::time::SystemTime, explicit_event: bool) -> bool {
        let changed = self.rules != rules;
        if changed {
            self.rules = rules;
            self.deadline = None;
            self.pending_scan = rules.is_some_and(|r| r.gate);
            return false;
        }
        if !rules.is_some_and(|r| r.gate) {
            self.deadline = None;
            self.pending_scan = false;
            return false;
        }
        // Existing hour-boundary wake also detects a backwards wall-clock
        // jump. Do not introduce a periodic poll when there is no deadline.
        let expired = self.deadline.is_some_and(|at|
            at.duration_since(now).ok().is_none_or(|wait| wait.is_zero() || wait.as_secs() > 3600));
        if std::mem::take(&mut self.pending_scan) || explicit_event || expired {
            self.deadline = None;
            true
        } else {
            false
        }
    }

    fn wait(&self, current: Option<AutoUpdateRules>, now: std::time::SystemTime) -> Option<std::time::Duration> {
        if self.rules != current || !current.is_some_and(|r| r.gate) { return None; }
        let wait = self.deadline?.duration_since(now).ok()?;
        (!wait.is_zero() && wait.as_secs() <= 3600).then_some(wait)
    }
}

// Ready filter reads build metadata only. This is deliberately separate from
// the main-button cache and from Home's first-AppID build observation.
mod ready_build_reads {
    use super::{AppId,InstalledGame,SteamId};
    use std::{collections::{HashMap,HashSet},path::Path,sync::{Arc,mpsc,atomic::{AtomicBool,Ordering}},
        time::{Duration,Instant}};
    const TTL:Duration=Duration::from_secs(10);
    const REFRESH:Duration=Duration::from_secs(8);
    const RETRY:Duration=Duration::from_secs(2);
    const BATCH:usize=128;

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(super) type Volume=local::odin_storage::LibraryId;
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    pub(super) type Volume=();

    pub(super) fn current_volume(root:&Path)->Option<Volume>{
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        {local::odin_storage::scanned_library(root).ok()}
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        {let _=root;Some(())}
    }

    fn same_copy(a:&InstalledGame,b:&InstalledGame)->bool{
        a.app_id==b.app_id && a.library==b.library && a.install_dir==b.install_dir
            && a.state==b.state && a.last_updated==b.last_updated
            && a.last_update_bytes==b.last_update_bytes && a.size_on_disk==b.size_on_disk
    }
    type Sample=(Instant,(u64,String));
    struct Record<V>{
        copy:Arc<InstalledGame>,volume:V,lease:Arc<AtomicBool>,pending:bool,
        sample:Option<Sample>,retry:Option<Instant>,
    }
    impl<V> Record<V>{
        fn revoke_pending(&mut self){
            if self.pending{
                self.lease.store(false,Ordering::Release);
                self.lease=Arc::new(AtomicBool::new(true));
                self.pending=false;
            }
        }
        fn fresh(&self,now:Instant)->Option<&(u64,String)>{
            let (at,value)=self.sample.as_ref()?;
            (now.checked_duration_since(*at).is_some_and(|age|age<TTL)&&value.0!=0).then_some(value)
        }
    }
    impl<V> Drop for Record<V>{
        fn drop(&mut self){self.lease.store(false,Ordering::Release);}
    }

    struct Publication{app:AppId,lease:Arc<AtomicBool>,sample:Option<Sample>}
    struct Flight{rx:mpsc::Receiver<Publication>,leases:Vec<(AppId,Arc<AtomicBool>)>}
    struct Job<V>{copy:Arc<InstalledGame>,volume:V,lease:Arc<AtomicBool>}
    pub(super) struct Request<V>{jobs:Vec<Job<V>>,tx:mpsc::Sender<Publication>}
    impl<V> Request<V>{
        pub(super) fn run(self,mut read:impl FnMut(&InstalledGame,&V,&AtomicBool)->Option<(u64,String)>,
            mut now:impl FnMut()->Instant,mut repaint:impl FnMut())
        {
            for job in self.jobs{
                if !job.lease.load(Ordering::Acquire){continue;}
                let at=now();
                let sample=read(&job.copy,&job.volume,&job.lease).filter(|(build,_)|*build!=0).map(|value|(at,value));
                if !job.lease.load(Ordering::Acquire){continue;}
                if self.tx.send(Publication{app:job.copy.app_id,lease:job.lease,sample}).is_err(){break;}
                repaint();
            }
            // Wake after the final sender is dropped, including a wholly
            // retired batch, so a current batch can acquire the same lane.
            drop(self.tx);
            repaint();
        }
    }
    pub(super) fn read_build(copy:&InstalledGame,volume:&Volume,lease:&AtomicBool)->Option<(u64,String)>{
        if !lease.load(Ordering::Acquire){return None;}
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        {
            if current_volume(&copy.library).as_ref()!=Some(volume)||volume.check_launch(&copy.install_dir).is_err(){return None;}
        }
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let _=volume;
        if !lease.load(Ordering::Acquire){return None;}
        let value=local::manage::installed_build_uncached_for_ready(copy)?;
        if !lease.load(Ordering::Acquire){return None;}
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        {
            if current_volume(&copy.library).as_ref()!=Some(volume)||volume.check_launch(&copy.install_dir).is_err(){return None;}
        }
        (value.0!=0).then_some(value)
    }

    pub(super) struct Probe<V=Volume>{
        scope:Option<(SteamId,u64)>,
        scan:u64,
        records:HashMap<AppId,Record<V>>,
        flight:Option<Flight>,
    }
    impl<V> Default for Probe<V>{
        fn default()->Self{Self{scope:None,scan:0,records:HashMap::new(),flight:None}}
    }
    impl<V:Clone+PartialEq> Probe<V>{
        pub(super) fn retire(&mut self){
            self.scope=None;self.records.clear();
            // Never replace the receiver/start a second reader while an
            // existing OS read is blocked; its dropped leases reject results.
        }
        pub(super) fn forget(&mut self,id:AppId){self.records.remove(&id);}
        pub(super) fn retain_current(&mut self,mut eligible:impl FnMut(&InstalledGame)->bool){
            self.records.retain(|_,record|eligible(&record.copy));
        }
        pub(super) fn forget_if(&mut self,id:AppId,eligible:impl FnOnce(&InstalledGame)->bool){
            if self.records.get(&id).is_some_and(|record|eligible(&record.copy)){self.forget(id);}
        }
        pub(super) fn reconcile(&mut self,scope:(SteamId,u64),scan:u64,copies:&[&InstalledGame],
            ready_folders:bool,mut volume:impl FnMut(&Path)->Option<V>){
            if scope.0==0||scope.1==0{self.retire();return;}
            if self.scope!=Some(scope){self.retire();self.scope=Some(scope);}
            if self.scan!=scan||!ready_folders{
                for record in self.records.values_mut(){record.revoke_pending();}
            }
            self.scan=scan;
            let mut seen=HashSet::with_capacity(copies.len());
            let mut keep=HashSet::with_capacity(copies.len());
            let mut volumes:HashMap<&Path,Option<V>>=HashMap::new();
            for &copy in copies{
                if !seen.insert(copy.app_id){
                    keep.remove(&copy.app_id);self.records.remove(&copy.app_id);continue;
                }
                if copy.app_id==0||!copy.library.is_absolute()||!copy.install_dir.is_absolute(){continue;}
                let Some(volume)=volumes.entry(copy.library.as_path()).or_insert_with(||volume(&copy.library)).as_ref() else{continue;};
                keep.insert(copy.app_id);
                if self.records.get(&copy.app_id).is_some_and(|old|same_copy(&old.copy,copy) && &old.volume==volume){continue;}
                self.records.insert(copy.app_id,Record{copy:Arc::new((*copy).clone()),volume:volume.clone(),
                    lease:Arc::new(AtomicBool::new(true)),pending:false,sample:None,retry:None});
            }
            // Loss of current licence, family, folder, worker or selected
            // copy removes its metadata lease. Reappearance is a new lease.
            self.records.retain(|id,_|keep.contains(id));
        }
        pub(super) fn poll(&mut self,mut now:impl FnMut()->Instant){
            let Some(flight)=&self.flight else{return;};
            loop{
                match flight.rx.try_recv(){
                    Ok(item)=>{
                        let Some(record)=self.records.get_mut(&item.app) else{continue;};
                        if !Arc::ptr_eq(&record.lease,&item.lease)||!item.lease.load(Ordering::Acquire){continue;}
                        record.pending=false;
                        let received=now();
                        // Start of the actual read, not queue/paint/end time.
                        record.sample=item.sample.filter(|(at,value)|
                            received.checked_duration_since(*at).is_some_and(|age|age<TTL)&&value.0!=0);
                        record.retry=record.sample.is_none().then(||received+RETRY);
                    }
                    Err(mpsc::TryRecvError::Empty)=>return,
                    Err(mpsc::TryRecvError::Disconnected)=>break,
                }
            }
            for (app,lease) in &flight.leases{
                if let Some(record)=self.records.get_mut(app).filter(|r|Arc::ptr_eq(&r.lease,lease)){
                    if record.pending{record.pending=false;record.retry=Some(now()+RETRY);}
                }
            }
            self.flight=None;
        }
        pub(super) fn start(&mut self,copies:&[&InstalledGame],now:Instant,submit:impl FnOnce(Request<V>)){
            if self.scope.is_none()||self.flight.is_some(){return;}
            let mut jobs=Vec::new();
            // Cold/expired rows first. Earlier still-confirmed items refresh
            // before TTL, not by replacing the whole page's samples at once.
            for cold in [true,false]{
                for copy in copies{
                    let Some(record)=self.records.get_mut(&copy.app_id) else{continue;};
                    if jobs.len()>=BATCH{break;}
                    if record.pending||record.retry.is_some_and(|at|now<at)||!same_copy(&record.copy,copy){continue;}
                    let is_cold=record.fresh(now).is_none();
                    let warm_due=record.sample.as_ref().is_some_and(|(at,_)|now.saturating_duration_since(*at)>=REFRESH);
                    if cold!=is_cold||(!is_cold&&!warm_due){continue;}
                    record.pending=true;
                    jobs.push(Job{copy:record.copy.clone(),volume:record.volume.clone(),lease:record.lease.clone()});
                }
            }
            if jobs.is_empty(){return;}
            let leases=jobs.iter().map(|job|(job.copy.app_id,job.lease.clone())).collect();
            let(tx,rx)=mpsc::channel();
            self.flight=Some(Flight{rx,leases});
            submit(Request{jobs,tx});
        }
        pub(super) fn sample(&self,copy:&InstalledGame,now:Instant)->Option<&(u64,String)>{
            let record=self.records.get(&copy.app_id)?;
            if !same_copy(&record.copy,copy){return None;}
            record.fresh(now)
        }
        pub(super) fn repaint_after(&self,now:Instant)->Option<Duration>{
            let target=if self.flight.is_some(){TTL}else{REFRESH};
            let metadata=self.records.values().flat_map(|record|{
                let age=record.sample.as_ref().map(|(at,_)|now.saturating_duration_since(*at));
                [age.and_then(|a|target.checked_sub(a)).filter(|d|!d.is_zero()),
                    record.retry.and_then(|at|at.checked_duration_since(now)).filter(|d|!d.is_zero())]
            }).flatten().min();
            // While visible, a blocked/panicked worker cannot permanently
            // strand cold cards if its normal completion wake was lost.
            [metadata,self.flight.as_ref().map(|_|Duration::from_secs(1))].into_iter().flatten().min()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{cell::Cell,path::PathBuf};
        fn game(id:AppId,slot:&str)->InstalledGame {
            let root=PathBuf::from(if cfg!(windows){r"C:\synthetic"}else{"/synthetic"}).join(slot);
            InstalledGame{app_id:id,name:"fixture".into(),install_dir:root.join("steamapps/common/fixture"),library:root,
                size_on_disk:121,last_updated:Some(2),last_update_bytes:Some(3),last_played:None,
                playtime_minutes:None,state:model::InstallState::Installed}
        }
        fn request(p:&mut Probe<u8>,rows:&[&InstalledGame],at:Instant)->Option<Request<u8>>{
            let mut req=None;p.start(rows,at,|r|req=Some(r));req
        }
        fn finish(p:&mut Probe<u8>,req:Request<u8>,at:Instant,build:u64){
            req.run(|_,_,lease|{assert!(lease.load(Ordering::Acquire));Some((build,"public".into()))},||at,||{});
            p.poll(||at);
        }

        #[test]
        fn w52_ready_read_cache_warms_unchanged_scan_and_expires_exactly(){
            let a=game(1,"a");let b=game(2,"b");let rows=[&a,&b];
            let t=Instant::now();let mut p=Probe::<u8>::default();
            p.reconcile((7,4),1,&rows,true,|_|Some(1));
            assert!(p.sample(&a,t).is_none());
            let req=request(&mut p,&rows,t).unwrap();
            assert!(request(&mut p,&rows,t).is_none(),"one reader");
            finish(&mut p,req,t,17);
            assert_eq!(p.sample(&a,t).unwrap().0,17);
            // Same exact accepted build evidence survives an ordinary local
            // rescan; pending folder evidence itself does not allow Ready.
            p.reconcile((7,4),2,&rows,false,|_|Some(1));
            assert_eq!(p.sample(&a,t+Duration::from_secs(1)).unwrap().0,17);
            p.reconcile((7,4),2,&rows,true,|_|Some(1));
            assert!(request(&mut p,&rows,t+Duration::from_secs(7)).is_none());
            let refresh=request(&mut p,&rows,t+REFRESH).unwrap();
            assert_eq!(p.sample(&a,t+REFRESH).unwrap().0,17);
            assert!(p.sample(&a,t+TTL).is_none());
            finish(&mut p,refresh,t+TTL,18);
            assert_eq!(p.sample(&a,t+TTL).unwrap().0,18);
            assert!(p.sample(&a,t+TTL+TTL).is_none());
        }

        #[test]
        fn w52_ready_old_scan_or_owner_receipt_never_publishes_or_starts_second_flight(){
            let a=game(1,"a");let rows=[&a];let t=Instant::now();let mut p=Probe::<u8>::default();
            p.reconcile((7,4),1,&rows,true,|_|Some(1));
            let old=request(&mut p,&rows,t).unwrap();
            let old_lease=old.jobs[0].lease.clone();
            p.reconcile((7,4),2,&rows,true,|_|Some(1));
            assert!(!old_lease.load(Ordering::Acquire));
            assert!(request(&mut p,&rows,t).is_none());
            // Synthetic late completion from durable old reader.
            old.tx.send(Publication{app:1,lease:old_lease,sample:Some((t,(99,"public".into())))}).unwrap();
            drop(old);p.poll(||t);
            assert!(p.sample(&a,t).is_none());
            let old=request(&mut p,&rows,t).unwrap();
            let old_lease=old.jobs[0].lease.clone();
            p.reconcile((8,5),2,&rows,true,|_|Some(1));
            assert!(!old_lease.load(Ordering::Acquire));
            old.tx.send(Publication{app:1,lease:old_lease,sample:Some((t,(99,"public".into())))}).unwrap();
            drop(old);p.poll(||t);
            assert!(p.sample(&a,t).is_none());
            let current=request(&mut p,&rows,t).unwrap();
            finish(&mut p,current,t,19);
            assert_eq!(p.sample(&a,t).unwrap().0,19);
        }

        #[test]
        fn w52_ready_copy_volume_removal_duplicate_and_failed_read_fail_closed(){
            let a=game(7,"a");let b=game(7,"b");let rows=[&a];let t=Instant::now();let mut p=Probe::<u8>::default();
            p.reconcile((7,4),1,&rows,true,|_|Some(1));
            let req=request(&mut p,&rows,t).unwrap();finish(&mut p,req,t,20);
            assert!(p.sample(&b,t).is_none(),"different library/path");
            p.reconcile((7,4),1,&rows,true,|_|Some(2));
            assert!(p.sample(&a,t).is_none(),"same path and same manifest stamps/size replaced volume");
            let replacement=request(&mut p,&rows,t).unwrap();finish(&mut p,replacement,t,21);
            assert_eq!(p.sample(&a,t).unwrap().0,21,"new volume only after its fresh bytes");
            p.reconcile((7,4),1,&rows,true,|_|Some(3));
            let removed=request(&mut p,&rows,t).unwrap();
            // Current entitlement/worker revocation can happen off-page.
            p.retain_current(|_|false);
            p.reconcile((7,4),1,&[],true,|_|Some(3));
            let reads=Cell::new(0);
            removed.run(|_,_,_|{reads.set(reads.get()+1);Some((31,"public".into()))},||t,||{});
            p.poll(||t);
            assert_eq!(reads.get(),0);
            p.reconcile((7,4),1,&rows,true,|_|Some(3));
            assert!(p.sample(&a,t).is_none());
            let req=request(&mut p,&rows,t).unwrap();
            req.run(|_,_,_|None,||t,||{});p.poll(||t);
            assert!(p.sample(&a,t).is_none());
            assert!(request(&mut p,&rows,t).is_none(),"failed read bounded retry");
            p.reconcile((7,4),1,&[&a,&b],true,|_|Some(2));
            assert!(p.sample(&a,t).is_none()&&p.sample(&b,t).is_none());
            assert!(request(&mut p,&[&a,&b],t+RETRY).is_none(),"duplicate candidate rejected");
        }

        #[test]
        fn w52_ready_reader_is_bounded_and_retires_only_exact_active_rows(){
            let games:Vec<_>=(1..=1000).map(|id|game(id,"multi")).collect();
            let rows:Vec<_>=games.iter().collect();
            let t=Instant::now();let mut p=Probe::<u8>::default();
            let probes=Cell::new(0);
            p.reconcile((7,4),1,&rows,true,|_|{probes.set(probes.get()+1);Some(1)});
            assert_eq!(probes.get(),1,"one current volume identity per root");
            let first=p.records.get(&1).unwrap().copy.clone();
            p.reconcile((7,4),1,&rows,true,|_|Some(1));
            assert!(Arc::ptr_eq(&first,&p.records.get(&1).unwrap().copy),"unchanged draw retains exact referenced row");
            let req=request(&mut p,&rows,t).unwrap();
            assert_eq!(req.jobs.len(),BATCH);
            finish(&mut p,req,t,22);
            assert_eq!(rows.iter().filter(|g|p.sample(g,t).is_some()).count(),BATCH);
            let next=request(&mut p,&rows,t).unwrap();
            assert_eq!(next.jobs.len(),BATCH);
            p.retire();
            let reads=Cell::new(0);
            next.run(|_,_,_|{reads.set(reads.get()+1);Some((22,"public".into()))},||t,||{});
            p.poll(||t);
            assert_eq!(reads.get(),0);
            assert!(p.sample(rows[0],t).is_none());
        }
    }

}

fn copy_action_projection(
    state:&client::State,id:AppId,copy:Option<&InstalledGame>,soundtrack:impl Fn()->bool,
    uninstalling:bool,available:impl FnOnce(&InstalledGame)->bool,
)->MainAction{
    // Keep precisely the common real CTA priority; Ready uses the same
    // predicates while supplying a frame-indexed soundtrack and readback.
    if state.playing==Some(id)&&copy.is_some_and(|g|g.app_id==id)&&!soundtrack(){return MainAction::Running;}
    if let Some(progress)=state.moving.get(&id){return MainAction::Moving(progress.fraction());}
    if let Some(progress)=state.backing_up.get(&id){return MainAction::BackingUp(progress.fraction());}
    if state.install_script.contains_key(&id)||state.shader_compiling.contains_key(&id){return MainAction::Preparing;}
    if let Some(action)=download_action_for_copy(state,id,copy){return action;}
    let soundtrack=soundtrack();
    match copy{
        Some(_) if uninstalling=>MainAction::Uninstalling,
        Some(_) if soundtrack=>MainAction::StorePage,
        Some(g)=>installed_action(state,g,||available(g)),
        None if soundtrack=>MainAction::StorePage,
        None if state.apps.as_ref().is_some_and(|a|a.contains_key(&id))=>MainAction::Install,
        None=>MainAction::StorePage,
    }
}
pub(crate) fn ready_family_permitted(state:&client::State,id:AppId)->bool{
    use client::family::Availability;
    let authority=client::family::inspect(state,id);
    matches!(&authority.availability,Availability::Available{free_copies,..} if *free_copies>0)
        || matches!(&authority.availability,Availability::NoFamily)
        || (authority.is_owned_by_viewer()&&matches!(&authority.availability,Availability::Excluded))
}
fn observed_build_needs_update(state:&client::State,g:&InstalledGame,build:u64,branch:&str)->bool{
    let latest=state.apps.as_ref().and_then(|a|a.get(&g.app_id)).and_then(|o|visible_release(&o.branches,branch));
    build!=0&&latest.is_some_and(|b|b.build_id!=build)
}

/// Canonical non-Steam compatibility runtime catalog.
/// `None` is always Default; when `include_linux_tools` is true, Native,
/// Proton (Default), and discovered Proton/compat builds follow in order.
pub(crate) fn non_steam_runtime_catalog_from(
    include_linux_tools: bool,
    builds: impl IntoIterator<Item = (String, String)>,
) -> Vec<(Option<String>, String)> {
    let mut compatible = vec![(None, t!("Default").to_owned())];
    if include_linux_tools {
        compatible.push((Some(client::NATIVE.to_owned()), t!("Native").to_owned()));
        compatible.push((Some(client::DEFAULT_PROTON.to_owned()), "Proton (Default)".to_owned()));
        for (key, title) in builds {
            if !valid_shortcut_pin_shape(&key) {
                continue;
            }
            if !compatible.iter().any(|(pin, _)| pin.as_deref() == Some(key.as_str())) {
                compatible.push((Some(key), title));
            }
        }
    }
    compatible
}

pub(crate) fn active_non_steam_runtime_catalog() -> Vec<(Option<String>, String)> {
    #[cfg(not(windows))]
    {
        non_steam_runtime_catalog_from(true, client::proton_builds())
    }
    #[cfg(windows)]
    {
        non_steam_runtime_catalog_from(false, std::iter::empty())
    }
}

fn valid_shortcut_pin_shape(pin: &str) -> bool {
    !pin.is_empty() && pin.len() <= 256
        && !pin.chars().any(|c| c.is_control() || matches!(c, '/' | '\\'))
}

/// Shareable, immutable Big Picture snapshot of Favorites, Hidden, account
/// static collections, and (on ARM64) dynamic collection sources. Hot scroll
/// frames reuse the same `Arc` and monotonic `generation` in O(1) without
/// cloning sets/members or re-sorting collections.
#[derive(Clone, Debug)]
pub(crate) struct BpCollectionSnapshot {
    pub(crate) generation: u64,
    pub(crate) collection_rev: u64,
    pub(crate) favorites: Arc<BTreeSet<AppId>>,
    pub(crate) hidden: Arc<BTreeSet<AppId>>,
    pub(crate) collections: Arc<Vec<(String, String, BTreeSet<AppId>, bool)>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) dynamic: Arc<Vec<(bool, archive::DynamicCollection)>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BpCollectionSnapshotStamp {
    collection_rev: u64,
    visible: bool,
    demo: bool,
    owner: SteamId,
    login: u64,
    online: bool,
    logged_in: bool,
    state_demo: bool,
    account: Option<SteamId>,
    hide_collections: bool,
    collections_loaded: bool,
    base_owner: Option<SteamId>,
    favorites_len: usize,
    hidden_len: usize,
    collections_len: usize,
    base_len: usize,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    collection_owner: Option<SteamId>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    collection_demo: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    device_groups_view: Option<(usize, usize)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    account_dynamic_ptr: usize,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    account_dynamic_len: usize,
}

static NEXT_BP_COLLECTION_SNAPSHOT_GEN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[derive(Default)]
pub struct Library {
    recent_history_read: Option<RecentHistoryRead>,
    pending_dlc: BTreeMap<u64,FrozenDlcReview>,
    // Keep the legacy values separate from the current account's projection,
    // so neither the old eframe snapshot nor a new account inherits the latter.
    language_legacy: BTreeMap<AppId, String>,
    /// Declarative library layout tree from the active theme (empty = default Aurora library).
    layout: Option<SharedLibraryLayout>,
    /// This frame's downloads (paused?) and queue, for the right-click menu.
    downloading: HashMap<AppId, bool>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    download_builds: download_builds::Probe,
    queued: BTreeSet<AppId>,
    rt: Option<tokio::runtime::Handle>,
    egui: Option<egui::Context>,
    favorites: BTreeSet<AppId>,
    hidden: BTreeSet<AppId>,
    show_hidden: bool,
    hidden_only: bool,
    soundtracks_only: bool,
    news_view: bool,
    custom: Vec<CustomGame>,
    shortcut_property_book: ShortcutPropertyBook,
    plugin_shortcuts: PluginShortcutCache,
    running_shortcuts: Arc<Mutex<ShortcutLaunches>>,
    shortcut_lease_lifetime: Arc<()>,
    /// Index into `custom` when a non-Steam game is open.
    custom_selected: Option<usize>,
    /// Key of the selected Decky plugin shortcut in desktop library view.
    plugin_selected: Option<egui::Id>,
    adding: Option<CustomGame>,
    prefix_choice: Option<ShortcutPrefixChoice>,
    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    shortcut_history_login: Arc<std::sync::atomic::AtomicU64>,
    /// Steam's non-Steam games being picked for import (shortcut, ticked).
    importing: Option<(SteamId, Vec<(local::shortcuts::Shortcut, bool)>)>,
    /// In-flight background read of Steam's `shortcuts.vdf`.
    importing_rx: Option<(SteamId, std::sync::mpsc::Receiver<Vec<local::shortcuts::Shortcut>>)>,
    selected: Option<AppId>,
    search: String,
    filter: Filter,
    sort: Sort,
    tile: f32,
    games: HashMap<AppId, GameSettings>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    launch_options_book: Option<LaunchOptionsBook>,
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    launch_options_revisions: HashMap<(SteamId, AppId), u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    wrappers_dirty: std::sync::atomic::AtomicBool,
    dialog: Option<Dialog>,
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    classic_uninstall: Option<ClassicUninstallReview>,
    /// Games being uninstalled in the background: (name, progress, result).
    uninstalling: HashMap<AppId, Uninstalling>,
    /// Installed build and branch per game, read from disk now and then.
    builds: HashMap<AppId, HashMap<std::path::PathBuf, (std::time::Instant, Option<u64>, u64, String)>>,
    ready_builds: ready_build_reads::Probe,
    reports: HashMap<AppId, AppliedReport>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    qa_verify_request: QaCheckRequest,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    qa_verify_epoch: Option<client::VerifyQaEpoch>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pending_integrity_verify: HashMap<AppId, client::IntegrityVerifyRequest>,
    pending: Option<String>,
    events: HashMap<AppId, news::EventsSlot>,
    news_language: &'static str,
    news_selection: Option<AppId>,
    /// Games whose news and player counts are kept (above the 10 "What's new" reads).
    recent: super::RecentApps,
    /// People playing each game right now: (last asked, count).
    players: HashMap<AppId, (std::time::Instant, news::PlayersSlot)>,
    reader: Option<Reader>,
    props: Option<props::Props>,
    /// A game's reviews, opened from the link row.
    reviews: Option<super::reviews::ReviewWindow>,
    install_dialog: Option<InstallDialog>,
    /// Games to put on the desktop once their install finishes.
    collections: Vec<Collection>,
    collections_rev: u64,
    bp_collection_snapshot: Option<(BpCollectionSnapshotStamp, Arc<BpCollectionSnapshot>)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    private_games_rev: u64,
    #[cfg(test)]
    bp_collection_snapshot_builds: usize,
    hide_collections: bool,
    collapsed_groups: BTreeSet<String>,
    collections_view: Option<CollectionsView>,
    /// Game currently being dragged from the sidebar to drop into a collection.
    dragging_game: Option<(AppId, String)>,
    /// See `Saved::collections_base`.
    collections_base: Option<(u64, client::collections::Collections)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    collection_owner: Option<SteamId>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    parked_collections: BTreeMap<SteamId, archive::Profile>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    device_collections: archive::Device,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    collection_demo: bool,
    /// Signed-in account (collections belong to it).
    account: Option<u64>,
    /// Steam's collections were read this session, so changes can go up.
    collections_loaded: bool,
    collections_saving: bool,
    /// W185: show the local-only warning once while blocked changes remain.
    static_cloud_write_notice_shown: bool,
    /// After a failed save, when to try again.
    collections_retry: Option<std::time::Instant>,
    through_steam: bool,
    adv: AdvFilters,
    /// Naming a new collection (with a game to put in it), or renaming one.
    naming: Option<(Option<usize>, String, Option<AppId>)>,
    /// Launch waiting on a Steam Cloud conflict choice.
    cloud_hold: Option<CloudHold>,
    cloud_toast_turns: HashMap<AppId, (SteamId, u64, u64)>,
    initial_cloud_conflicts: InitialCloudConflictNotices,
    flags: Option<super::settings::SharedFlags>,
    /// Device-wide inherited policy, separate from the actor's hard gate.
    default_auto_updates: bool,
    default_update_revision: u64,
    auto_update_revision: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    auto_update_schedule: AutoUpdateSchedule,
    /// Updates already queued automatically this session.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    auto_queued: client::download::AutomaticUpdateBook,
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    auto_queued: BTreeSet<AppId>,
    /// Manual update requests dispatched in the current frame window so
    /// multi-copy "Update all" preserves the actor's per-AppID single-writer queue.
    update_dispatch_inflight: HashMap<AppId, (SteamId, u64, u64, PathBuf)>,
    /// Games whose cloud usage was looked up this session.
    cloud_checked: BTreeSet<AppId>,
    /// A right-click menu choice, applied after the frame's drawing.
    menu_request: Option<(AppId, MenuAct)>,
    /// Games to put on the desktop once installed, with their library folder.
    shortcut_after_install: BTreeMap<AppId, std::path::PathBuf>,
    seen_finished: BTreeSet<AppId>,
    storage_dialog: Option<super::storage_ui::StorageDialog>,
    /// "Change Preferred Copy" open for a family game, with the picked lender.
    preferred_copy: Option<(AppId, Option<SteamId>)>,
    pending_preferred_copy: Option<u64>,
    preferred_copy_request_id: u64,
    /// A Family load initiated by the game page is still pending.
    family_loading: bool,
    /// Sidebar grouped by recent activity instead of the theme's grouping.
    recent_order: bool,
    editing_shortcut: Option<(usize, egui::Id)>,
}

impl Extension for Library {
    fn manifest(&self) -> Manifest {
        Manifest { id: "library", name: "Library", author: "Aurora", description: "Your games, owned and installed", core: true, ..Manifest::DEFAULT }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("library", "Library", icons::BOOKS).main().order(20)]
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        self.preferred_copy = None;
        self.custom_selected = None;
        self.plugin_selected = None;
        self.collections_view = None;
        self.dialog = None;
        self.reader = None;
        match arg {
            Some("hidden") => {
                self.selected = None;
                self.hidden_only = true;
                self.soundtracks_only = false;
                self.news_view = false;
                return;
            }
            Some("soundtracks") => {
                self.selected = None;
                self.soundtracks_only = true;
                self.hidden_only = false;
                self.news_view = false;
                return;
            }
            Some("news") => {
                self.selected = None;
                self.news_view = true;
                self.hidden_only = false;
                self.soundtracks_only = false;
                return;
            }
            _ => {
                self.hidden_only = false;
                self.soundtracks_only = false;
                self.news_view = false;
            }
        }
        if arg == Some("restore") {
            self.selected = None;
            self.pending = Some("restore".into());
            return;
        }
        // Links can ask for an action: "add", "install:ID", "uninstall:ID", "verify:ID".
        if arg == Some("add") {
            self.editing_shortcut = None;
            self.adding = Some(CustomGame::default());
            return;
        }
        match arg.and_then(|a| a.split_once(':')) {
            Some((action, id)) => {
                self.selected = id.parse().ok();
                self.pending = Some(action.to_string());
            }
            None => {
                let parsed: Option<AppId> = arg.and_then(|a| a.parse().ok());
                if parsed.is_some_and(|id| id > 0x8000_0000)
                    && let Some(owner) = self.active_shortcut_owner()
                {
                    self.sync_plugin_shortcuts_live(owner, true);
                    if let Some(steam_root) = self.plugin_shortcuts.vdf_steam_root.clone() {
                        self.sync_vdf_shortcut_context(owner, &steam_root, true);
                    }
                }
                let plugin_key = parsed.and_then(|id| {
                    self.visible_plugin_shortcuts_for(self.active_shortcut_owner())
                        .find(|e| e.shortcut.app_id == id)
                        .map(PluginShortcutEntry::key)
                });
                if let Some(key) = plugin_key {
                    self.plugin_selected = Some(key);
                    self.selected = None;
                } else {
                    self.selected = parsed;
                }
                // A plain details link must not retarget an earlier deferred install/verify.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.selected.is_some() || self.plugin_selected.is_some() { self.pending = None; }
            }
        }
    }

    fn on_event(&mut self, event: &client::Event, ctx: &mut Ctx) {
        if matches!(event, client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
            | client::Event::LaunchEpoch { .. } | client::Event::Link(_)
            | client::Event::Connecting | client::Event::ConnectingScoped { .. }
            | client::Event::ConnectionError { .. } | client::Event::ConnectionErrorScoped { .. }
            | client::Event::LoginCancelled | client::Event::LoginFailed(_))
        {
            self.recent_history_read = None;
        }
        if let client::Event::PlayerGames { steam_id, result } = event
            && crate::offline_ui::session_owner(ctx.state) == Some(*steam_id)
        {
            self.recent_history_read = result.as_ref().ok()
                .and_then(|_| RecentHistoryRead::observe(ctx.state));
        }
        if matches!(event, client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
            | client::Event::LaunchEpoch { .. } | client::Event::Link(_)
            | client::Event::Connecting | client::Event::ConnectionError { .. }
            | client::Event::LoginCancelled | client::Event::LoginFailed(_))
        {
            self.initial_cloud_conflicts.retire(ctx.state);
            self.ready_builds.retire();
        }
        if matches!(event,client::Event::ConnectingScoped{..}|client::Event::ConnectionErrorScoped{..}) {
            self.ready_builds.retire();
        }
        if let client::Event::DownloadFinished{app_id,..}=event { self.ready_builds.forget(*app_id); }
        if let client::Event::Download(status)=event {
            self.ready_builds.forget_if(status.app_id,|copy|
                download_action_for_copy(ctx.state,status.app_id,Some(copy)).is_some());
        }
        if matches!(event,client::Event::GameLaunching{..}|client::Event::GameStarted{..}){
            self.ready_builds.retire();
        }
        if matches!(event,client::Event::Family{..}|client::Event::FamilyRunningApps{..}
            |client::Event::Licenses{..}|client::Event::Apps(_)){
            // The Ready reader has no standing authority after a receipt's
            // real entitlement/family gate changes, even off the Ready page.
            self.ready_builds.retain_current(|copy|
                ctx.state.apps.as_ref().and_then(|apps|apps.get(&copy.app_id))
                    .is_some_and(|app|!local::is_music_kind(&app.kind))
                && ready_family_permitted(ctx.state,copy.app_id));
        }
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        {
            let context=if let client::Event::LaunchEpoch{owner,epoch}=event {
                (*owner,*epoch)
            } else { (ctx.state.steam_id,ctx.state.launch_epoch) };
            let retire=matches!(event,client::Event::LoggedIn{..}|client::Event::LoggedOut{..}
                |client::Event::LoginFailed(_)|client::Event::ConnectionError{..})
                || crate::offline_ui::session_owner(ctx.state)!=Some(context.0);
            if self.classic_uninstall.as_ref().is_some_and(|r|retire||r.scope!=context) {
                self.classic_uninstall=None;
                if matches!(self.dialog,Some(Dialog::Uninstall)){self.dialog=None;}
            }
            for job in self.uninstalling.values() {
                job.admission.retire_for_context(context, retire, || job.review.revoke());
            }
        }
        // Retire pending history writes at the same login/epoch boundaries as native launches.
        #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
        if matches!(event, client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
            | client::Event::LoginFailed(_) | client::Event::ConnectionError { .. }
            | client::Event::LaunchEpoch { .. })
        {
            self.shortcut_history_login.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        {
            let mut launches=self.running_shortcuts.lock().unwrap();
            match event {
                client::Event::LoggedIn{..}|client::Event::LoggedOut{..}|client::Event::LoginFailed(_)
                |client::Event::ConnectionError{..}|client::Event::GameLaunching{..}|client::Event::GameStarted{..}
                    => launches.revoke_lease(),
                client::Event::LaunchEpoch{owner,epoch}=>launches.keep_only_context(*owner,*epoch,
                    ctx.state.playing.is_none()&&ctx.state.launching.is_none()),
                _ => launches.keep_only_context(ctx.state.steam_id,ctx.state.launch_epoch,
                    ctx.state.playing.is_none()&&ctx.state.launching.is_none()
                        && matches!(ctx.state.phase,client::state::Phase::LoggedIn)),
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.pending_integrity_verify.retain(|_, request|
                request.matches_context(ctx.state.steam_id, ctx.state.launch_epoch)
                    && crate::offline_ui::session_owner(ctx.state) == Some(request.owner()));
            if let client::Event::IntegrityVerify(event) = event {
                use client::IntegrityVerifyEvent as E;
                let (request, accepted) = match event {
                    E::Accepted(snapshot) => (Some(snapshot.ticket.request()), Some(true)),
                    E::Rejected { request, .. } => (Some(request), Some(false)),
                    E::Terminal(snapshot) => (Some(snapshot.ticket.request()), None),
                    E::Progress(_) => (None, None),
                };
                if let Some(request) = request
                    && self.pending_integrity_verify.get(&request.app_id()) == Some(request) {
                    self.pending_integrity_verify.remove(&request.app_id());
                    if accepted == Some(true) {
                        ctx.toast(t!("Verifying files…"));
                    } else if accepted == Some(false) {
                        ctx.toast(t!("The request could not be sent. Review the changes and try again."));
                    }
                }
            }
        }
        self.pending_dlc.retain(|_,frozen|frozen.draft.scope.owner==ctx.state.steam_id
            &&frozen.draft.scope.epoch==ctx.state.launch_epoch);
        if let client::Event::DlcPlanReceipt{owner,login_epoch,app_id,ticket,accepted}=event {
            let exact=self.pending_dlc.get(ticket).is_some_and(|frozen|frozen.draft.scope.owner==*owner
                &&frozen.draft.scope.epoch==*login_epoch&&frozen.draft.scope.app==*app_id
                &&*owner==ctx.state.steam_id&&*login_epoch==ctx.state.launch_epoch);
            if exact && let Some(frozen)=self.pending_dlc.remove(ticket) {
                // Admission proves the actor accepted the frozen work, not
                // that every preference in an unchecked draft was eligible.
                if *accepted && frozen.catalog_matches(ctx.state) && self.save_verified_dlc_preferences(&frozen) {
                    ctx.toast(t!("Added to downloads"));
                } else if *accepted {
                    ctx.toast(t!("The game or its installation has changed. Return to the game and try again."));
                } else {
                    ctx.toast(t!("The request could not be sent. Review the changes and try again."));
                }
            }
        }

        match event {
            client::Event::DownloadFinished { app_id, .. } => {
                self.update_dispatch_inflight.remove(app_id);
            }
            client::Event::LoggedIn { .. }
            | client::Event::LoggedOut { .. }
            | client::Event::LoginFailed(_)
            | client::Event::ConnectionError { .. }
            | client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. })
            | client::Event::LaunchEpoch { .. } => {
                self.update_dispatch_inflight.clear();
            }
            _ => {}
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(event, client::Event::DownloadFinished { .. } | client::Event::LoggedOut { .. }
            | client::Event::LoginFailed(_) | client::Event::LoggedIn { .. })
        {
            self.download_builds.invalidate();
            if let Some(p) = &mut self.props {
                p.dlc_snapshot = None;
            }
        }
        if let Some(p) = &mut self.props {
            match event {
                client::Event::CloudSyncing { app_id } => p.browser.started_scoped(ctx.state,*app_id,std::time::Instant::now()),
                client::Event::CloudReport { report, .. } => p.browser.finished_scoped(ctx.state,report),
                client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. } | client::Event::LoginFailed(_)
                | client::Event::ConnectionError { .. } | client::Event::Link(_) => p.browser = Default::default(),
                client::Event::GameLaunching { app_id } | client::Event::GameStarted { app_id }
                    if *app_id == p.app => p.browser = Default::default(),
                _ => {}
            }
        }
        if self.cloud_hold.as_ref().is_some_and(|hold| hold.scope.owner != ctx.state.steam_id
            || hold.scope.login_epoch != ctx.state.launch_epoch || !crate::offline_ui::cloud_live(ctx.state))
        { self.cloud_hold = None; }
        let switched = matches!(event, client::Event::LoggedIn { steam_id, .. }
            if self.account.is_some_and(|owner| owner != *steam_id));
        if switched || matches!(event, client::Event::LoggedOut { .. } | client::Event::LoginFailed(_) | client::Event::ConnectionError { .. }) {
            self.replace_game_language_projection(BTreeMap::new());
            self.reader = None;
            self.news_selection = None;
            self.cloud_hold = None;
            self.cloud_checked.clear();
            self.clear_plugin_shortcuts();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                self.retire_account_prompts();
                self.invalidate_qa_check(3029110);
                self.qa_verify_epoch = None;
                self.reports.clear();
                self.switch_collections(None);
                self.account = None;
            }
            self.bump_collections_rev();
        }
        // An uninstall can end while another page is open.
        self.finish_uninstalls(ctx);
        if let Some(r) = &mut self.reviews {
            r.on_event(event, ctx);
        }
        match event {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            client::Event::VerifyFinished { app_id, result, qa_request } => self.verify_finished(ctx, *app_id, result, *qa_request),
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            client::Event::VerifyFinished { app_id, result } => self.verify_finished(ctx, *app_id, result),
            client::Event::MoveFinished { app_id, result } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { self.invalidate_qa_check(*app_id); self.reports.remove(app_id); }
                let name = ctx
                    .state
                    .app_name(*app_id)
                    .map(String::from)
                    .or_else(|| ctx.local.games.iter().find(|g| g.app_id == *app_id).map(|g| g.name.clone()))
                    .unwrap_or_else(|| app_id.to_string());
                match result {
                    Ok(rep) => {
                        ctx.toast(t!("{name} moved to {path}", name = name, path = rep.to_library.display()));
                        ctx.act(extensions::Action::ReloadLocal);
                    }
                    Err(e) => {
                        tracing::warn!(app_id = *app_id, error = %e, "Move finished with error");
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            let msg = install_storage::failure(e);
                            let shown = if msg == *e { format_generic_io_error(e) } else { i18n::tr_dyn(&msg) };
                            ctx.toast(shown);
                            ctx.act(extensions::Action::ReloadLocal);
                        }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        ctx.toast(format_generic_io_error(e));
                    }
                }
            }
            client::Event::BackupFinished { app_id, result } => {
                let name = ctx
                    .state
                    .app_name(*app_id)
                    .map(String::from)
                    .or_else(|| ctx.local.games.iter().find(|g| g.app_id == *app_id).map(|g| g.name.clone()))
                    .unwrap_or_else(|| app_id.to_string());
                match result {
                    Ok(rep) => ctx.toast(t!("{name} backed up to {path}", name = name, path = rep.backup_dir.display())),
                    Err(e) => {
                        tracing::warn!(app_id = *app_id, error = %e, "Backup finished with error");
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            let msg = install_storage::failure(e);
                            let shown = if msg == *e { format_generic_io_error(e) } else { i18n::tr_dyn(&msg) };
                            ctx.toast(shown);
                        }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        ctx.toast(format_generic_io_error(e));
                    }
                }
            }
            client::Event::RestoreFinished { result } => match result {
                Ok(rep) => {
                    ctx.toast(t!("{name} restored to {path}", name = rep.name, path = rep.library.display()));
                    ctx.act(extensions::Action::ReloadLocal);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Restore finished with error");
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        let msg = install_storage::failure(e);
                        let shown = if msg == *e { format_generic_io_error(e) } else { i18n::tr_dyn(&msg) };
                        ctx.toast(shown);
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    ctx.toast(format_generic_io_error(e));
                }
            },
            client::Event::LoggedIn { steam_id, .. } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.account != Some(*steam_id) {
                    self.builds.clear();
                    self.auto_queued.clear();
                    self.auto_update_schedule = AutoUpdateSchedule::default();
                }
                self.cloud_hold = None;
                self.retire_family_requests();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    self.switch_collections((ctx.state.account != "demo").then_some(*steam_id));
                    self.collection_demo = ctx.state.account == "demo";
                    self.invalidate_qa_check(3029110);
                    self.qa_verify_epoch = (!self.collection_demo).then(|| client::session::qa_verify::new_account_epoch(*steam_id)).flatten();
                }
                if self.account != Some(*steam_id) {
                    self.cancel_shortcut_dialogs();
                    self.custom_selected = None;
                    self.plugin_selected = None;
                }
                self.account = Some(*steam_id);
                #[cfg(not(test))]
                self.restore_saved_game_languages(client::family::viewer(ctx.state)
                    .filter(|owner| *owner == *steam_id && ctx.state.launch_epoch != 0));
                #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
                if *steam_id != 0 && ctx.state.account != "demo" {
                    // Restore a trusted current cache after restart/relogin;
                    // never try to adopt the former unowned extension field.
                    self.launch_options_book = LaunchOptionsBook::read(&client::store::config_dir()).ok();
                }
                if *steam_id != 0 && ctx.state.account != "demo" {
                    self.migrate_legacy_shortcuts(*steam_id);
                    self.sync_plugin_shortcuts_live(*steam_id, true);
                    self.sync_vdf_shortcut_context(*steam_id, &ctx.local.steam_root, true);
                } else {
                    self.clear_plugin_shortcuts();
                }
                self.collections_loaded = false;
                self.collections_saving = false;
                self.collections_retry = None;
                self.bump_collections_rev();
                self.send_cloud_settings(ctx);
                if !client::STANDALONE_ARM || (*steam_id != 0 && ctx.state.online() && ctx.state.account != "demo") {
                    ctx.send(Command::LoadSteamCollections);
                }
                // Account-wide play history, for "Recent games".
                ctx.send(Command::LoadPlayerGames { steam_id: *steam_id, language: i18n::language().steam_name().into() });
            }
            client::Event::LoggedOut { .. } => {
                self.collections_loaded = false;
                self.collections_saving = false;
                self.collections_retry = None;
                self.cancel_shortcut_dialogs();
                self.custom_selected = None;
                self.plugin_selected = None;
                self.account = None;
                self.clear_plugin_shortcuts();
                self.bump_collections_rev();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    self.builds.clear();
                    self.auto_queued.clear();
                    self.auto_update_schedule = AutoUpdateSchedule::default();
                }
                self.retire_family_requests();
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            client::Event::LaunchEpoch { owner, epoch } => {
                self.auto_queued.retain_pending(|o, e, _| (o, e) == (*owner, *epoch));
            }
            client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. })
            | client::Event::ConnectionError { .. } | client::Event::LoginFailed(_) => {
                self.bump_collections_rev();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    self.auto_queued.retain_pending(|_, _, _| false);
                    self.auto_update_schedule = AutoUpdateSchedule::default();
                }
                self.retire_family_requests();
            }
            client::Event::Family { steam_id, .. } if ctx.state.steam_id == *steam_id => {
                self.family_loading = false;
            }
            client::Event::PreferredCopyChanged { request_id, steam_id, result, .. }
                if ctx.state.steam_id == *steam_id && self.pending_preferred_copy == Some(*request_id) =>
            {
                self.pending_preferred_copy = None;
                match result {
                    Ok(()) => {
                        self.preferred_copy = None;
                        ctx.toast(t!("Preferred copy updated."));
                    }
                    Err(error) => ctx.toast(t!("Steam didn't accept that: {error}", error = error)),
                }
            }
            client::Event::Apps(_) => {
                self.send_cloud_settings(ctx);
                self.auto_update(ctx);
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            client::Event::HeldDownloads { owner, state } if *owner == ctx.state.steam_id => {
                for item in state.skipped() {
                    self.auto_queued.forget_blocked(item.app_id, |release| item.blocks(release));
                }
            }
            client::Event::GameStopped { .. } => self.auto_update(ctx),
            client::Event::RelaunchForSteamDrm { app_id } => {
                let Some(g) = ctx.local.games.iter().find(|g| g.app_id == *app_id).cloned() else { return };
                if client::STANDALONE_ARM {
                    ctx.toast(t!("{name} requested Steam DRM. Aurora will ask before opening Steam.", name = g.name.clone()));
                } else {
                    ctx.toast(t!("{name} uses Steam DRM: starting it again through Steam", name = g.name.clone()));
                }
                let args = self.launch_args_for(*app_id);
                self.launch_or_notice(ctx, *app_id, g.install_dir, args);
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            client::Event::SteamCollections(_) | client::Event::SteamCollectionsSaved { .. }
                if !self.active_collection_account(ctx.state) => {}
            client::Event::SteamCollections(Ok(list)) => {
                self.merge_steam_collections(list);
                // Keep filter-backed Steam collections separately, out of the static save/delete path.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    self.record_dynamic_collections(ctx.state.steam_id, list);
                    self.bump_collections_rev();
                }
            }
            client::Event::SteamCollectionsSaved { save, delete, result } => {
                // A retired save must not advance a newly opened account baseline.
                // The provider's owner/turn receipt is still required to distinguish
                // identical old and new transactions.
                if !self.collections_saving || !self.collections_loaded
                    || self.account != Some(ctx.state.steam_id)
                    || self.collections_base.as_ref().map(|(owner, _)| *owner) != Some(ctx.state.steam_id)
                {
                    return;
                }
                self.collections_saving = false;
                match result {
                    Ok(()) => {
                        self.collections_retry = None;
                        if let Some((_, base)) = &mut self.collections_base {
                            for (id, e) in save {
                                base.insert(id.clone(), e.clone());
                            }
                            for id in delete {
                                base.remove(id);
                            }
                        }
                        self.bump_collections_rev();
                    }
                    Err(e) => {
                        if self.collections_retry.is_none() {
                            ctx.toast(t!("Couldn't save collections to Steam: {error}", error = e));
                        }
                        self.collections_retry = Some(std::time::Instant::now() + std::time::Duration::from_secs(60));
                    }
                }
            }
            client::Event::LaunchScoped { scope, outcome } => {
                if ctx.state.matches_applied_launch_outcome(scope, outcome)
                    && self.cloud_hold.as_ref().is_some_and(|hold|
                        hold.scope.same_turn(scope) && hold.watch.is_none()
                            && matches!(outcome, client::LaunchOutcome::Cancelled | client::LaunchOutcome::Started
                                | client::LaunchOutcome::CloudFailed(_) | client::LaunchOutcome::Failed(_)))
                {
                    self.cloud_hold = None;
                }
            }
            client::Event::CloudChoiceReceipt { .. } => {
                self.refresh_terminal_cloud_hold(ctx.state);
            }
            client::Event::CloudHoldCancelRejected { scope, .. } => {
                if let Some(hold) = self.cloud_hold.as_mut().filter(|hold|
                    hold.scope == *scope && hold.scope.owner == ctx.state.steam_id
                    && hold.scope.login_epoch == ctx.state.launch_epoch && hold.cancel_wait.is_some())
                {
                    hold.cancel_rejected = true;
                    hold.cancel_wait = None;
                }
            }
            client::Event::CloudInitialConflictCheck { owner, epoch, app_id, read, review } => {
                self.initial_cloud_conflicts.observe(ctx.state, *owner, *epoch, *app_id, *read, review);
            }
            client::Event::CloudReport { report, held_launch } => {
                // A legacy AppID report cannot retire a choice or authorize a launch.

                let typed_active = ctx.state.cloud_choice_receipts.values().any(|(ticket, status)|
                    ticket.owner() == ctx.state.steam_id && ticket.epoch() == ctx.state.launch_epoch
                        && ticket.app_id() == report.app_id
                        && matches!(status, client::CloudChoiceStatus::Accepted { .. }
                            | client::CloudChoiceStatus::Irrevocable | client::CloudChoiceStatus::CancelRejected(_)))
                    || self.cloud_hold.as_ref().is_some_and(|hold| hold.app == report.app_id && hold.watch.is_some());
                let stamp = ctx.state.cloud_readout_stamp(report.app_id);
                let current = ctx.state.cloud.get(&report.app_id).is_some_and(|r|
                    r.finished == report.finished && r.errors == report.errors
                        && r.review_changed == report.review_changed
                        && r.uploaded == report.uploaded && r.downloaded == report.downloaded
                        && (matches!((&r.review, &report.review), (None, None))
                            || r.review.as_ref().zip(report.review.as_ref())
                                .is_some_and(|(a,b)| std::sync::Arc::ptr_eq(a,b))));
                let notify = if current {
                    stamp.is_some_and(|st| {
                        let key = (st.owner, st.epoch, st.turn);
                        self.cloud_toast_turns.retain(|_, k| k.0 == st.owner && k.1 == st.epoch);
                        self.cloud_toast_turns.insert(report.app_id, key) != Some(key)
                    })
                } else { false };
                let name = ctx.state.app_name(report.app_id).unwrap_or_default().to_string();
                if notify && !typed_active && report.review_changed && report.errors.is_empty() && !report.conflicts.is_empty() {
                    ctx.toast(t!("The saves changed. Review the latest versions and choose again."));
                }
                if let Some(args) = held_launch {
                    if self.cloud_enabled(report.app_id)
                        && let Some(scope) = ctx.state.current_cloud_launch_review_scope(report)
                        && crate::bigpicture::cloud_conflict::verified_origin(ctx.state, report) == Some(Some(scope))
                    {
                        let same = self.cloud_hold.as_ref().is_some_and(|hold|
                            hold.scope == scope && matches!((&hold.report.review, &report.review),
                                (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a,b)));
                        let waiting = self.cloud_hold.as_ref().is_some_and(|hold|
                            hold.watch.as_ref().is_some_and(|w| !w.finished() && !w.failed()) || hold.cancel_wait.is_some());
                        if !same && !waiting {
                            self.cloud_hold = Some(CloudHold { app: report.app_id, args: args.clone(), report: report.clone(),
                                scope, watch: None, cancel_wait: None, cancel_rejected: false,
                                opened_frame: None, draft: None });
                        }
                    }
                } else if notify && !typed_active && report.errors.is_empty() && report.uploaded > 0 {
                    ctx.toast(t!("{name}: saves uploaded to Steam Cloud", name = name));
                } else if notify && !typed_active && report.errors.is_empty() && report.downloaded > 0 {
                    ctx.toast(t!("{name}: newer saves downloaded from Steam Cloud", name = name));
                }
                if notify && !typed_active && !report.errors.is_empty()
                    && let Some(issue) = client::cloud::CloudIssue::from_report(report)
                {
                    // Never expose a path, account token or raw transfer error.
                    ctx.toast(crate::bigpicture::cloud_conflict::issue_reason(issue));
                }
                self.refresh_terminal_cloud_hold(ctx.state);
            }
            _ => {}
        }
        if let client::Event::DownloadFinished { app_id, result } = event {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.invalidate_qa_check(*app_id);
            {
                self.builds.remove(app_id);
                self.seen_finished.insert(*app_id);
                match result {
                    Ok(_) => {
                        ctx.toast_download_complete(t!("{name} is ready to play", name = ctx.state.app_name(*app_id).unwrap_or_default()));
                        ctx.act(extensions::Action::ReloadLocal);
                        self.shortcut_for_finished(ctx, *app_id);
                    }
                    Err(error) => {
                        if let client::DownloadFinishError::Failed(detail) = error {
                            tracing::warn!(app_id = *app_id, error = %detail, "Download finished with error");
                        }
                        ctx.toast(super::downloads::download_finish_notice(error, ctx.state.app_name(*app_id)));
                    }
                }
            }
        }
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        self.finish_uninstalls(ctx);
        self.sync_plugin_shortcuts_for_ctx(ctx, false);
        if (!self.uninstalling.is_empty()
            || !ctx.state.moving.is_empty()
            || !ctx.state.backing_up.is_empty()
            || ctx.state.restoring.is_some())
            && viewport_visible(ui)
        {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
        self.sync_download_sets(ctx.state);
        if self.tile == 0.0 {
            self.tile = 160.0;
        }
        let custom_layout = self
            .layout
            .as_ref()
            .and_then(|l| l.lock().ok())
            .map(|g| g.clone())
            .unwrap_or_default();
        if self.hide_collections {
            self.collections_view = None;
        }
        if !custom_layout.is_empty() {
            crate::theme_renderer::render_library(self, &custom_layout, ui, &t, ctx);
        } else {
            egui::Panel::left("library-list")
                .exact_size(280.0)
                .resizable(false)
                .frame(egui::Frame::new().fill(t.chrome).inner_margin(Margin { left: 12, right: 6, top: 14, bottom: 8 }))
                .show(ui, |ui| self.sidebar(ui, &t, ctx));
            egui::CentralPanel::default().frame(egui::Frame::new().fill(t.bg)).show(ui, |ui| match (self.collections_view, self.custom_selected, self.plugin_selected, self.selected) {
                (Some(CollectionsView::Overview), _, _, _) => self.collections_overview(ui, &t, ctx),
                (Some(CollectionsView::Detail(i)), _, _, _) => self.collection_detail(i, ui, &t, ctx),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                (Some(CollectionsView::Device(group)), _, _, _) => self.device_page(ui, &t, ctx, group),
                (None, Some(i), _, _) => self.custom_page(i, ui, &t, ctx),
                (None, None, Some(key), _) => self.plugin_shortcut_page(key, ui, &t, ctx),
                (None, None, None, Some(id)) => self.game_page(id, ui, &t, ctx),
                (None, None, None, None) if self.news_view => self.news_feed_page(ui, &t, ctx),
                (None, None, None, None) if self.hidden_only => self.hidden_games_page(ui, &t, ctx),
                (None, None, None, None) if self.soundtracks_only => self.soundtracks_page(ui, &t, ctx),
                (None, None, None, None) => self.home(ui, &t, ctx),
            });
        }
        self.paint_drag_preview(ui, &t, ctx);
        self.add_dialog(ui, &t, ctx);
        self.import_dialog(ui, &t, ctx);
        self.reader(ui, &t, ctx);
        self.install_window(ui, &t, ctx);
        let hidden_len = self.hidden.len();
        self.properties_window(ui, &t, ctx);
        if self.hidden.len() != hidden_len {
            self.bump_collections_rev();
        }
        self.run_pending(ctx);
        self.naming_dialog(ui, &t);
        if let Some(mut dlg) = self.storage_dialog.take()
            && dlg.show(ui, &t, ctx, "library")
        {
            self.storage_dialog = Some(dlg);
        }
        if let Some(r) = &mut self.reviews {
            if !r.show(ui, &t, ctx) {
                self.reviews = None;
            }
        }
        if let Some((id, act)) = self.menu_request.take() {
            self.apply_menu(ctx, id, act);
        }
        self.sync_collections(ctx);
    }

    /// `update:<id>` from the Downloads page: queue the update right away,
    /// with this game's own settings (branch, language, DLC), without
    /// opening its page.
    fn request(&mut self, what: &str, ctx: &mut Ctx) -> bool {
        let Some(id) = what.strip_prefix("update:").and_then(|i| i.parse::<AppId>().ok()) else { return false };
        let library = ctx.local.games.iter().find(|g| g.app_id == id).map(|g| g.library.clone());
        self.queue_install(ctx, id, library);
        true
    }

    fn settings(&mut self, ui: &mut Ui, ctx: &mut Ctx) -> bool {
        let t = ctx.theme.clone();
        let mut show = !self.hide_collections;
        super::settings::switch(ui, &t, t!("Show collections"), t!("Collection groups and the new collection button in the library sidebar, and the Add to collection menu on games."), &mut show);
        if self.hide_collections != !show {
            self.hide_collections = !show;
            self.bump_collections_rev();
        }
        if let Some(flags) = &self.flags {
            let mut f = *flags.lock().unwrap();
            super::settings::switch(ui, &t, t!("Show What's new"), t!("Show recent news from the games you play on the library home."), &mut f.show_whats_new);
            *flags.lock().unwrap() = f;
        }
        let reviewed = self.global_update_default_review();
        let mut automatic = reviewed.automatic;
        super::settings::switch(ui, &t, t!("Default automatic updates"), super::settings::update_default_detail(), &mut automatic);
        if automatic != reviewed.automatic {
            self.compare_global_update_default(reviewed, automatic);
        }
        // Non-Steam games added in the official client.
        egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).inner_margin(Margin::symmetric(14, 12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(w::text_medium(t!("Non-Steam games from Steam"), 14.0, t.text));
                    ui.add(egui::Label::new(w::text(t!("Adds the non-Steam games you added in the official Steam client (shortcuts.vdf) to Aurora's library."), 12.5, t.text_dim)).wrap());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::button(ui, &t, Some(icons::DOWNLOAD), t!("Import"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        self.begin_shortcut_import(ctx, ui.ctx().clone());
                    }
                });
            });
        });
        self.import_dialog(ui, &t, ctx);
        if !cfg!(windows) && !client::STANDALONE_ARM {
            let before = self.through_steam;
            super::settings::switch(ui, &t, t!("Start games through the official Steam client"), t!("Aurora uses the windowless Steam host by default. Turn this on for games that need the official Steam client."), &mut self.through_steam);
            if self.through_steam != before {
                client::launch_through_steam(self.through_steam);
            }
        }
        true
    }

    fn save(&self) -> Option<String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
        if self.wrappers_dirty.load(std::sync::atomic::Ordering::Relaxed) {
            let dir = client::store::config_dir();
            match WrapperFile::capture(self).write(&dir) {
                Ok(()) => self.wrappers_dirty.store(false, std::sync::atomic::Ordering::Relaxed),
                Err(err) => tracing::warn!(kind = ?err.kind(), "Could not save private game wrapper choices"),
            }
        }
        let mut games = self.games.clone();
        for (&app, legacy) in &self.language_legacy {
            if let Some(settings) = games.get_mut(&app) {
                settings.language.clone_from(legacy);
            }
        }
        let saved = Saved {
            tile: self.tile,
            games,
            default_auto_updates: Some(self.default_auto_updates),
            favorites: self.favorites.clone(),
            hidden: self.hidden.clone(),
            custom: self.custom.clone(),
            collections: self.collections.clone(),
            hide_collections: self.hide_collections,
            collapsed_groups: self.collapsed_groups.clone(),
            recent_order: self.recent_order,
            collections_base: self.collections_base.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            collection_owner: self.collection_owner,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            parked_collections: self.parked_collections.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            device_collections: self.device_collections.clone(),
            through_steam: self.through_steam,
            pending_shortcuts: self.shortcut_after_install.clone(),
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let saved = if self.collection_demo {
            Saved {
                favorites: Default::default(), hidden: Default::default(), collections: vec![],
                collections_base: None, collection_owner: None, ..saved
            }
        } else { saved };
        serde_json::to_string(&saved).ok()
    }

    fn tick(&mut self, ctx: &mut Ctx) {
        self.finish_uninstalls(ctx);
        self.sync_plugin_shortcuts_for_ctx(ctx, false);
        if crate::offline_ui::session_owner(ctx.state).is_some() && ctx.state.online() {
            self.bind_news_language(i18n::language().steam_name());
            self.flush_news_requests(ctx.state.steam_id, &ctx.state.country);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.auto_update_for_trigger(ctx, false);
    }

    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn load(&mut self, data: &str) {
        let saved: Saved = serde_json::from_str(data).unwrap_or_default();
        self.tile = if saved.tile > 0.0 { saved.tile } else { 160.0 };
        let gate = self.flags.as_ref().and_then(|f| f.lock().ok().map(|f| f.auto_updates)).unwrap_or(false);
        self.restore_update_preferences(&saved, gate);
        self.games = saved.games;
        self.language_legacy.clear();
        #[cfg(not(test))]
        self.restore_saved_game_languages(self.account);
        #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
        { self.launch_options_book = LaunchOptionsBook::read(&client::store::config_dir()).ok(); }
        self.favorites = saved.favorites;
        self.hidden = saved.hidden;
        self.custom = saved.custom;
        #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
        match WrapperFile::read(&client::store::config_dir()) {
            Ok(Some(prefs)) => prefs.restore(self),
            Ok(None) => {}
            Err(err) => tracing::warn!(kind = ?err.kind(), "Could not load private game wrapper choices"),
        }
        #[cfg(not(test))]
        match ShortcutPropertyBook::read(&client::store::config_dir()) {
            Ok(book) => {
                self.shortcut_property_book = book;
                self.restore_shortcut_properties();
            }
            Err(err) => tracing::warn!(kind = ?err.kind(), "Could not load shortcut properties"),
        }
        self.adding = None;
        self.editing_shortcut = None;
        self.custom_selected = None;
        self.plugin_selected = None;
        self.plugin_shortcuts.stamp = None;
        self.plugin_shortcuts.last_checked = None;
        self.plugin_shortcuts.last_loaded = None;
        self.plugin_shortcuts.vdf_stamp = None;
        self.plugin_shortcuts.vdf_last_checked = None;
        self.importing = None;
        self.importing_rx = None;
        self.collections = saved.collections;
        self.hide_collections = saved.hide_collections;
        self.collapsed_groups = saved.collapsed_groups;
        self.recent_order = saved.recent_order;
        self.collections_base = saved.collections_base;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.restore_collection_profiles(saved.collection_owner, saved.parked_collections, saved.device_collections);
        self.bump_collections_rev();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.private_games_rev = self.private_games_rev.wrapping_add(1);
        }
        self.through_steam = saved.through_steam;
        client::launch_through_steam(self.through_steam && !client::STANDALONE_ARM);
        self.sync_controller_overrides();
        self.sync_overlay_overrides();
        self.sync_background_download_overrides();
        self.shortcut_after_install = saved.pending_shortcuts;
    }
}

impl Library {
    /// Act on a link request once the library knows the game.
    fn run_pending(&mut self, ctx: &mut Ctx) {
        if self.pending.as_deref() == Some("restore") {
            self.pending = None;
            self.storage_dialog = Some(super::storage_ui::StorageDialog::Restore(super::storage_ui::RestoreDialog::new(ctx)));
            return;
        }
        let (Some(action), Some(id)) = (self.pending.clone(), self.selected) else { return };
        if ctx.state.apps.is_none() && ctx.local.games.iter().all(|g| g.app_id != id) {
            return; // wait for the library to load
        }
        self.pending = None;
        let installed = ctx.local.games.iter().find(|g| g.app_id == id).cloned();
        if is_soundtrack_app(ctx, id)
            && matches!(action.as_str(), "install" | "uninstall" | "verify" | "update" | "props" | "resetargs")
        {
            ctx.toast(soundtrack_notice());
            return;
        }
        match (action.as_str(), installed) {
            ("install", None) => self.open_install_dialog(ctx, id),
            ("uninstall", Some(g)) => self.open_classic_uninstall(ctx,&g),
            ("verify", Some(g)) => self.start_verify(ctx, &g),
            ("update", Some(g)) => self.queue_install(ctx, id, Some(g.library.clone())),
            ("props", _) => self.props = Some(props::Props { app: id, tab: props::PropTab::General, ..Default::default() }),
            ("news", _) => self.reader = Some(Reader { app: id, index: 0 }),
            ("reviews", _) => {
                let name = ctx.state.app_name(id).unwrap_or_default().to_string();
                self.reviews = Some(super::reviews::ReviewWindow::new(id, &name, true, false));
            }
            ("resetargs", _) => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    let owner = ctx.state.steam_id;
                    if let Some(expected) = self.launch_options_snapshot(owner, id)
                        && self.try_save_launch_options(owner, id, &expected, "").is_ok() {
                        ctx.toast(t!("Launch options cleared"));
                    } else {
                        ctx.toast(t!("Launch options could not be saved; try again."));
                    }
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                {
                    self.set_game_launch_options(id, String::new());
                    ctx.toast(t!("Launch options cleared"));
                }
            }
            _ => {}
        }
    }

    /// Tell the client where Steam's `userdata` is and which games have
    /// Steam Cloud turned off.
    pub(crate) fn send_cloud_settings(&mut self, ctx: &Ctx) {
        let enabled = self.cloud_global();
        let disabled = self.games.iter().filter(|(_, s)| s.cloud_off).map(|(id, _)| *id).collect();
        let steam_root = Some(ctx.local.steam_root.clone()).filter(|p| !p.as_os_str().is_empty());
        // Saving a cloud preference is NOT admission of a held launch.
        // Retire only an applied current launch terminal/choice receipt.
        ctx.send(Command::CloudPreferences { account: ctx.state.steam_id, steam_root, enabled, disabled });
    }

    fn cloud_global(&self) -> bool {
        self.flags.as_ref().is_none_or(|flags| flags.lock().is_ok_and(|f| f.cloud))
    }

    fn cloud_enabled(&self, id: AppId) -> bool {
        self.cloud_global() && !self.games.get(&id).is_some_and(|s| s.cloud_off)
    }

    /// Favorites, Hidden and the collections as Steam ids → contents. Gives
    /// collections made here a Steam id first.
    fn collections_local(&mut self) -> client::collections::Collections {
        use client::collections::{Entry, new_id};
        let mut m = client::collections::Collections::new();
        m.insert("favorite".into(), Entry { name: String::new(), games: self.favorites.clone() });
        m.insert("hidden".into(), Entry { name: String::new(), games: self.hidden.clone() });
        for c in &mut self.collections {
            let id = c.steam_id.get_or_insert_with(new_id).clone();
            m.insert(id, Entry { name: c.name.clone(), games: c.games.clone() });
        }
        m
    }

    /// Bring the collections in step with Steam's at sign-in: a three-way
    /// merge with what both sides last agreed on, so changes made here
    /// (even offline) and in the official client both stay.
    fn merge_steam_collections(&mut self, list: &[model::SteamCollection]) {
        use client::collections::{Collections, Entry, merge};
        let Some(account) = self.account else { return };
        // Dynamic collections are built from filters in Steam: not ours to change.
        let remote: Collections = list
            .iter()
            .filter(|c| !c.dynamic)
            .map(|c| {
                let name = if matches!(c.id.as_str(), "favorite" | "hidden") { String::new() } else { c.name.clone() };
                (c.id.clone(), Entry { name, games: c.games.iter().copied().collect() })
            })
            .collect();
        let local = self.collections_local();
        let base = match &self.collections_base {
            Some((who, base)) if *who == account => base.clone(),
            // First sync for this account: collections already here that
            // came from Steam start from Steam's copy; Favorites and Hidden
            // are joined with Steam's.
            _ => remote.iter().filter(|(id, _)| local.contains_key(*id) && !matches!(id.as_str(), "favorite" | "hidden")).map(|(k, v)| (k.clone(), v.clone())).collect(),
        };
        let merged = merge(&base, &local, &remote);
        self.favorites = merged.get("favorite").map(|e| e.games.clone()).unwrap_or_default();
        self.hidden = merged.get("hidden").map(|e| e.games.clone()).unwrap_or_default();
        // Keep the order on this PC; new ones from Steam go after, by name.
        let mut kept: Vec<Collection> = Vec::new();
        for c in std::mem::take(&mut self.collections) {
            let Some(id) = c.steam_id.clone() else { continue };
            if let Some(e) = merged.get(&id) {
                kept.push(Collection { name: e.name.clone(), games: e.games.clone(), steam_id: Some(id) });
            }
        }
        let mut new: Vec<Collection> = merged
            .iter()
            .filter(|(id, _)| !matches!(id.as_str(), "favorite" | "hidden") && !kept.iter().any(|c| c.steam_id.as_deref() == Some(id.as_str())))
            .map(|(id, e)| Collection { name: e.name.clone(), games: e.games.clone(), steam_id: Some(id.clone()) })
            .collect();
        new.sort_by_key(|c| c.name.to_lowercase());
        kept.extend(new);
        self.collections = kept;
        if let Filter::Collection(i) = self.filter {
            if i >= self.collections.len() {
                self.filter = Filter::All;
            }
        }
        if let Some(CollectionsView::Detail(i)) = self.collections_view {
            if i >= self.collections.len() {
                self.collections_view = Some(CollectionsView::Overview);
            }
        }
        self.collections_base = Some((account, remote));
        self.collections_loaded = true;
        self.collections_retry = None;
        self.bump_collections_rev();
    }

    /// Send what changed here since Steam's copy (after the sign-in merge,
    /// while online, one save at a time).
    fn sync_collections(&mut self, ctx: &mut Ctx) {
        if !self.collections_loaded || self.collections_saving || !ctx.state.online() {
            return;
        }
        if self.collections_retry.is_some_and(|at| std::time::Instant::now() < at) {
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.active_collection_account(ctx.state) || self.collections_base.as_ref().map(|b| b.0) != Some(ctx.state.steam_id)
            || matches!(self.collections_view, Some(CollectionsView::Device(_))) {
            return;
        }
        let local = self.collections_local();
        let Some((_, base)) = &self.collections_base else { return };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let local = archive::account_delta_source(local, base);
        let (save, delete, held) = client::collections::safe_cloud_diff(base, &local);
        if held && !self.static_cloud_write_notice_shown {
            ctx.toast(t!("Steam user collections are read-only to protect changes made on other devices."));
        }
        self.static_cloud_write_notice_shown = held;
        if save.is_empty() && delete.is_empty() {
            return;
        }
        self.collections_saving = true;
        ctx.send(Command::SaveSteamCollections {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            owner: ctx.state.steam_id,
            save, delete,
        });
    }

    /// Name a new collection, or rename one.
    fn naming_dialog(&mut self, ui: &mut Ui, t: &Theme) {
        let Some((index, name, _)) = &mut self.naming else { return };
        let mut done = None;
        ui::widgets::modal(ui.ctx(), egui::Id::unique("collection-name")).show(ui.ctx(), |ui| {
            ui.set_width(360.0);
            ui.label(w::text_bold(if index.is_some() { t!("Rename collection") } else { t!("New collection") }, 18.0, t.text));
            ui.add_space(8.0);
            let r = ui.add(egui::TextEdit::singleline(name).hint_text(t!("Name, e.g. Co-op with friends")).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0))).with_edit_menu();
            w::autofocus(&r, name.is_empty());
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let ok = !name.trim().is_empty();
                let save = ui.add_enabled_ui(ok, |ui| w::button(ui, t, Some(icons::CHECK), t!("Save"), w::Kind::Primary, w::Size::Md)).inner.clicked();
                if ok && (save || enter) {
                    done = Some(true);
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Md).clicked() {
                    done = Some(false);
                }
            });
        });
        match done {
            Some(true) => {
                let (index, name, game) = self.naming.take().expect("open");
                let name = name.trim().to_string();
                match index {
                    Some(i) => {
                        if let Some(c) = self.collections.get_mut(i) {
                            c.name = name;
                            self.bump_collections_rev();
                        }
                    }
                    None => {
                        let from_game = game.is_some();
                        let col = Collection { name, games: game.into_iter().collect(), steam_id: Some(client::collections::new_id()) };
                        self.collapsed_groups.remove(&collection_key(&col));
                        self.collections.push(col);
                        self.bump_collections_rev();
                        let new_idx = self.collections.len() - 1;
                        if matches!(self.filter, Filter::Collection(_)) {
                            self.filter = Filter::All;
                        }
                        if !from_game {
                            self.selected = None;
                            self.custom_selected = None;
                            self.plugin_selected = None;
                            self.collections_view = Some(CollectionsView::Detail(new_idx));
                        }
                    }
                }
            }
            Some(false) => self.naming = None,
            None if ui.input(|i| i.key_pressed(egui::Key::Escape)) => self.naming = None,
            None => {}
        }
    }

    /// Saves changed both here and in the cloud: ask which to keep, like Steam.
    fn refresh_terminal_cloud_hold(&mut self, state: &client::State) {
        let Some(hold) = self.cloud_hold.as_mut() else { return };
        let Some(watch) = hold.watch.as_mut() else { return };
        watch.observe(state);
        let replacement = crate::bigpicture::cloud_conflict::replacement_for_terminal_choice(
            state, &hold.report, hold.scope, watch).cloned();
        if let Some(report) = replacement {
            hold.report = report;
            hold.watch = None;
            hold.cancel_wait = None;
            hold.cancel_rejected = false;
            hold.opened_frame = None;
            hold.draft = None;
        } else if !watch.current(state) {
            // The owner/connection has changed; this is not a claim of admission.
            self.cloud_hold = None;
        } else if watch.finished() || watch.bypass_admitted() {
            let scope=hold.scope;
            let report=hold.report.clone();
            self.clear_scoped_cloud_hold_after_receipt(state,scope,&report);
        }
    }

    fn cloud_conflict_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        use crate::bigpicture::cloud_conflict::{ChoiceWatch, ConflictAction, ConflictSummary, DriveLocation,
            file_count_label, timestamp_label, verified_origin, conflict_names, cloud_restore_choice};
        if self.cloud_hold.as_ref().is_some_and(|hold| hold.scope.owner != ctx.state.steam_id
            || hold.scope.login_epoch != ctx.state.launch_epoch || !crate::offline_ui::cloud_live(ctx.state))
        { self.cloud_hold = None; }
        self.refresh_terminal_cloud_hold(ctx.state);
        let Some(hold) = &mut self.cloud_hold else { return };
        if hold.watch.as_ref().is_some_and(ChoiceWatch::is_backgrounded) { return; }
        if hold.watch.is_none() && hold.cancel_wait.is_none()
            && (verified_origin(ctx.state, &hold.report) != Some(Some(hold.scope))
                || !ctx.state.matches_applied_launch_outcome(&hold.scope, &client::LaunchOutcome::HeldCloudReview))
        { return; }
        let frame = ui.ctx().cumulative_frame_nr();
        let armed = frame > *hold.opened_frame.get_or_insert(frame);
        let scope = hold.scope;
        let app = hold.app;
        let name = ctx.state.app_name(app).unwrap_or_default().to_string();
        let names = conflict_names(&hold.report);
        let default_dir = ctx.local.games.iter().find(|g| g.app_id == app).map(|g| g.install_dir.clone());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let display_dir = match hold.args.selected_install_dir(app, &ctx.local.installations) {
            Ok(Some(selected)) => Some(selected),
            Ok(None) => default_dir,
            Err(_) => None,
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let display_dir = default_dir;
        let drive = display_dir
            .as_deref()
            .map(|dir| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mount = ctx
                    .local
                    .installations
                    .iter()
                    .chain(&ctx.local.games)
                    .find(|g| g.install_dir == dir)
                    .and_then(|g| local::odin_storage::scanned_library(&g.library).ok())
                    .map(|id| id.mount_point().to_path_buf());
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let mount: Option<PathBuf> = None;
                DriveLocation::classify(dir, &ctx.local.steam_root, mount.as_deref())
            })
            .unwrap_or(DriveLocation::Internal);
        let summary = ConflictSummary::from_report(&hold.report, drive);
        // Escape vetoes all pointer/key activations in the same frame.
        let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let mut choice = None;
        let mut draft = None;
        ui::widgets::modal(ui.ctx(), egui::Id::unique(("cloud-conflict", app))).show(ui.ctx(), |ui| {
            ui.set_width(580.0);
            ui.horizontal(|ui| {
                ui.label(w::text(icons::WARNING, 28.0, t.away));
                ui.vertical(|ui| {
                    ui.label(w::text_bold(t!("Steam Cloud conflict"), 19.0, t.text));
                    ui.label(w::text(format!("{name} · {} {}", icons::DRIVES, summary.drive.label()), 13.5, t.text_dim));
                });
            });
            ui.add_space(6.0);
            ui.add(egui::Label::new(w::text(t!("Check that these saves belong to this account. Uploading local saves can replace files in Steam Cloud."), 13.5, t.text_dim)).wrap());
            ui.add_space(8.0);
            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.columns(2, |cols| {
                    cols[0].label(w::caption_text(t, t!("Local saves")));
                    cols[0].label(w::text(format!("{} · {}", file_count_label(summary.local_file_count), ui::bytes(summary.local_total_bytes)), 12.5, t.text));
                    cols[0].label(w::text(format!("{}: {}", t!("Modified"), timestamp_label(summary.local_latest_time)), 12.0, t.text_dim));
                    cols[0].label(w::text(format!("{}: {}", t!("Drive location"), summary.drive.label()), 12.0, t.text_dim));

                    cols[1].label(w::caption_text(t, t!("Cloud saves")));
                    if summary.cloud_file_count == 0 {
                        cols[1].label(w::text(t!("No cloud copy"), 12.5, t.away));
                    } else {
                        cols[1].label(w::text(format!("{} · {}", file_count_label(summary.cloud_file_count), ui::bytes(summary.cloud_total_bytes)), 12.5, t.text));
                        cols[1].label(w::text(format!("{}: {}", t!("Modified"), timestamp_label(summary.cloud_latest_time)), 12.0, t.text_dim));
                    }
                });
            });
            ui.add_space(8.0);
            for c in hold.report.conflicts.iter().take(6) {
                w::panel(t).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let file = c.name.rsplit(['/', '%']).next().unwrap_or(&c.name);
                    ui.label(w::text_semibold(file, 13.5, t.text)).on_hover_text(&c.name);
                    ui.columns(2, |cols| {
                        cols[0].label(w::caption_text(t, t!("ON THIS PC")));
                        cols[0].label(w::text(format!("{} · {}", timestamp_label(c.local_time), ui::bytes(c.local_size)), 12.5, t.text));
                        cols[1].label(w::caption_text(t, t!("IN STEAM CLOUD")));
                        if hold.report.files.iter().any(|file| file.name == c.name) {
                            cols[1].label(w::text(format!("{} · {}", timestamp_label(c.cloud_time), ui::bytes(c.cloud_size)), 12.5, t.text));
                        } else {
                            cols[1].label(w::text(t!("No cloud copy"), 12.5, t.away));
                        }
                    });
                });
                ui.add_space(4.0);
            }
            if hold.report.conflicts.len() > 6 {
                ui.label(w::text(t!("and {n} more files", n = hold.report.conflicts.len() - 6), 12.5, t.text_faint));
            }
            ui.add_space(6.0);
            if summary.can_use_cloud {
                ui.add(egui::Label::new(w::text(t!("Before overwriting local saves, Aurora copies conflicting files to a timestamped rollback backup."), 12.5, t.text_dim)).wrap());
            } else {
                ui.add(egui::Label::new(w::text(t!("Some conflicting files have no cloud copy. Review them before uploading, or cancel to leave saves untouched."), 12.5, t.away)).wrap());
            }
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                let cancel_label = if let Some(watch) = &hold.watch { watch.cancel_label() }
                    else if hold.cancel_wait.is_some() { t!("Cancelling…") } else { t!("Cancel") };
                let cancel_enabled = hold.watch.as_ref().map_or(hold.cancel_wait.is_none(), |w| w.can_cancel() || w.close_only());
                let cancel_resp = ui.add_enabled_ui(cancel_enabled, |ui|
                    w::button(ui, t, Some(icons::X), cancel_label, w::Kind::Secondary, w::Size::Md)).inner;
                let receipt_id = hold.report.review.as_ref().map(|r| std::sync::Arc::as_ptr(r) as usize).unwrap_or(0);
                let focus_key = egui::Id::unique(("cloud-conflict-cancel-focus", scope));
                if ui.ctx().data(|d| d.get_temp::<usize>(focus_key)) != Some(receipt_id) {
                    cancel_resp.request_focus();
                    ui.ctx().data_mut(|d| d.insert_temp(focus_key, receipt_id));
                }
                if cancel_resp.clicked() { choice = Some(0); }
                if hold.watch.as_ref().is_some_and(ChoiceWatch::failed) && !ctx.state.cloud_syncing.contains(&app)
                    && w::button(ui, t, Some(icons::REFRESH), t!("Refresh cloud files"), w::Kind::Secondary, w::Size::Md).clicked()
                    && choice != Some(0)
                { choice = Some(4); }
                if hold.watch.is_none() && hold.cancel_wait.is_none() && armed {
                    let selection = hold.draft.map(|(action, _)| action);
                    let local_kind = if selection == Some(ConflictAction::KeepLocalUpload) { w::Kind::Primary } else { w::Kind::Secondary };
                    let cloud_kind = if selection == Some(ConflictAction::UseCloudWithBackup) { w::Kind::Primary } else { w::Kind::Secondary };
                    if w::button(ui, t, Some(icons::DESKTOP), t!("Keep local & upload"), local_kind, w::Size::Md).clicked() {
                        draft = Some(ConflictAction::KeepLocalUpload);
                    }
                    if summary.can_use_cloud
                        && w::button(ui, t, Some(icons::DOWNLOAD), t!("Use cloud & back up local first"), cloud_kind, w::Size::Md).clicked()
                    {
                        draft = Some(ConflictAction::UseCloudWithBackup);
                    }
                    let can_continue = hold.draft.is_some_and(|(_, chosen_frame)| frame > chosen_frame);
                    if ui.add_enabled_ui(can_continue, |ui|
                        w::button(ui, t, Some(icons::PLAY), t!("Continue"), w::Kind::Primary, w::Size::Md)).inner.clicked() {
                        choice = Some(1);
                    }
                    // Existing hold cannot be consumed through unscoped Play.
                    ui.add_enabled_ui(false, |ui| {
                        w::button(ui, t, Some(icons::PLAY), t!("Play without syncing"), w::Kind::Ghost, w::Size::Md);
                    });
                    ui.label(w::text(crate::bigpicture::cloud_conflict::scoped_bypass_reason(), 13.5, t.text_dim));
                }
            });
            if let Some(watch) = &hold.watch {
                ui.label(w::text(watch.note(), 13.5, t.text_dim));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            } else if let Some(at) = hold.cancel_wait {
                ui.label(w::text(if at.elapsed() >= std::time::Duration::from_secs(15) {
                    t!("Cancellation has not been confirmed. The launch may still be pending.")
                } else { t!("Waiting for cancellation confirmation…") }, 13.5, t.text_dim));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            } else if hold.cancel_rejected {
                ui.label(w::text(t!("Cancellation was rejected. The launch has not been confirmed cancelled."), 13.5, t.away));
            }
        });
        if escaped { choice = Some(0); draft = None; }
        if choice == Some(0) {
            if let Some(watch) = hold.watch.as_mut() {
                if watch.rejected_before_admission()
                    && verified_origin(ctx.state, &hold.report) == Some(Some(scope))
                    && ctx.state.matches_applied_launch_outcome(&scope, &client::LaunchOutcome::HeldCloudReview)
                {
                    // A refusal before admission leaves the exact review
                    // intact; reopen with a new frame and no source draft.
                    hold.watch = None;
                    hold.opened_frame = None;
                    hold.draft = None;
                } else if watch.close_only() {
                    watch.dismiss_presentation();
                    hold.draft = None;
                } else if watch.can_cancel() {
                    ctx.send(watch.ticket.cancel_command());
                    // Ctx.send has no admission result. Wait for a real receipt.
                    watch.requested_cancel(true);
                }
            } else if hold.cancel_wait.is_none() {
                ctx.send(Command::CancelHeldCloudLaunch { scope });
                hold.cancel_wait = Some(std::time::Instant::now());
                hold.cancel_rejected = false;
                hold.draft = None;
            }
            return;
        }
        if choice == Some(4) {
            if hold.watch.as_ref().is_some_and(ChoiceWatch::failed) && !ctx.state.cloud_syncing.contains(&app)
                && let Some(install_dir) = display_dir
            {
                if let Some(cmd) = ctx.state.cloud_recheck_command(app, install_dir) {
                    ctx.send(cmd);
                    // The check is non-writing. A fresh report, not enqueue,
                    // will decide whether the old watch/hold gets replaced.
                }
            }
            return;
        }
        // Pointer source selection is draft only, including if Continue was
        // also clicked in this frame. Explicit next-frame Continue is separate.
        if let Some(action) = draft {
            hold.draft = Some((action, frame));
            return;
        }
        let Some(choice) = choice else { return };
        if !armed || hold.watch.is_some() || hold.cancel_wait.is_some()
            || verified_origin(ctx.state, &hold.report) != Some(Some(scope))
            || !ctx.state.matches_applied_launch_outcome(&scope, &client::LaunchOutcome::HeldCloudReview)
            || ctx.state.cloud_syncing.contains(&app) || ctx.state.playing == Some(app)
        { return; }
        let Some(dir) = display_dir else { return };
        if choice == 3 {
            hold.draft = None;
            return;
        }
        let Some((action, chosen_frame)) = hold.draft else { return };
        if frame <= chosen_frame { return; }
        if let Some(block) = family_cloud_resume_block(ctx.state, Some(scope)) {
            hold.draft = None;
            ctx.toast(block.notice());
            return;
        }
        let decision = match action {
            ConflictAction::KeepLocalUpload => client::cloud::ConflictChoice::PerFile { keep_local: names, keep_cloud: vec![] },
            ConflictAction::UseCloudWithBackup => cloud_restore_choice(&hold.report),
            _ => return,
        };
        if let Some(ticket) = client::CloudChoiceTicket::prepare(scope.owner, scope.login_epoch, Some(scope), &hold.report)
            && let Some(command) = ticket.resolve_command(dir, decision, Some(hold.args.clone()))
        {
            ctx.send(command);
            hold.watch = Some(ChoiceWatch::new(ticket));
            hold.draft = None;
        } else {
            hold.draft = None;
            ctx.toast(t!("The request could not be sent. Recheck the saves before submitting again."));
        }
    }

    /// "What's new": the latest update posts from games you play, newest first.
    fn whats_new(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, recent: &[(AppId, &str, u64)]) {
        if !self.whats_new_enabled() {
            return;
        }
        let ids: Vec<_> = recent.iter().map(|g| g.0).collect();
        let (posts, loading) = self.whats_new_posts_with_limit(
            &ids,
            whats_new::DEFAULT_PER_APP,
            whats_new::DEFAULT_MAX_AGE_SECS,
        );
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if posts.is_empty() && !loading {
            return;
        }
        if w::section(ui, t, t!("What's new"), Some(t!("Hide"))) {
            self.set_whats_new_enabled(false);
            ctx.toast(t!("What's new hidden. You can turn it back on in Settings → Library."));
            ui.ctx().request_repaint();
            return;
        }
        // Steam's event images are 16:9 (800x450): a 16:9 slot shows them whole.
        let card = vec2(300.0, 300.0 * 9.0 / 16.0 + 80.0);
        egui::ScrollArea::horizontal().id_salt("whats-new").show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                if posts.is_empty() {
                    for _ in 0..4 {
                        let (r, _) = ui.allocate_exact_size(card, Sense::hover());
                        w::skeleton(ui, t, r, t.corner());
                    }
                }
                for (id, index, e) in posts.iter().take(12) {
                    let (r, resp) = ui.allocate_exact_size(card, Sense::click());
                    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                    let age = now.saturating_sub(e.time) / 86_400;
                    let when = match age {
                        0 => t!("Today").to_string(),
                        1 => t!("Yesterday").to_string(),
                        2..=6 => t!("This week").to_string(),
                        _ => ui::date(e.time),
                    };
                    ui.painter().text(r.left_top(), Align2::LEFT_TOP, when, w::font(12.0), t.text_faint);
                    let img = Rect::from_min_size(r.min + vec2(0.0, 18.0), vec2(card.x, card.x * 9.0 / 16.0));
                    match e.capsule.as_deref().or(e.header.as_deref()) {
                        Some(u) => w::image_or_title(ui, t, img, u, &e.title, t.corner_small()),
                        None => w::image_or_title(ui, t, img, &art::header(*id), &e.title, t.corner_small()),
                    }
                    if hover > 0.0 {
                        ui.painter().rect_stroke(img, t.corner_small(), Stroke::new(2.0, t.accent.gamma_multiply(hover)), egui::StrokeKind::Inside);
                    }
                    let text_rect = Rect::from_min_max(pos2(r.left(), img.bottom() + 6.0), r.max);
                    let mut job = egui::text::LayoutJob::simple(e.title.clone(), w::font_semibold(13.5), t.text, card.x);
                    job.wrap.max_rows = 2;
                    job.wrap.overflow_character = Some('…');
                    let galley = ui.painter().layout_job(job);
                    ui.painter().galley(text_rect.min, galley, t.text);
                    let game = ctx.state.app_name(*id).unwrap_or_default().to_string();
                    let icon = Rect::from_min_size(pos2(r.left(), r.bottom() - 18.0), vec2(16.0, 16.0));
                    let ok = ctx.state.apps.as_ref().and_then(|a| a.get(id)).and_then(|o| o.icon.as_deref()).is_some_and(|h| w::paint_cover(ui, icon, &art::icon(*id, h), CornerRadius::same(3)));
                    let x = if ok { icon.right() + 6.0 } else { r.left() };
                    ui.painter().text(pos2(x, icon.center().y), Align2::LEFT_CENTER, game, w::font(12.0), t.text_dim);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.reader = Some(Reader { app: *id, index: *index });
                    }
                }
            });
        });
        ui.add_space(26.0);
    }

    /// Right-click menu for a game anywhere in the library, like Steam's.
    fn game_menu(&mut self, t: &Theme, ctx: &Ctx, resp: &egui::Response, id: AppId, installed: bool, running: bool) {
        let fav = self.favorites.contains(&id);
        let hid = self.hidden.contains(&id);
        let music = is_soundtrack_app(ctx, id);
        let pick = std::cell::Cell::new(None);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let popup_key = resp.id.with("w32-library-stop-popup");
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let popup_open = std::cell::Cell::new(false);
        resp.context_menu(|ui| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            popup_open.set(true);
            let offer = LibraryStop::offered(ctx.state, id);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let offer = if ctx.state.account == "demo" {
                offer
            } else if ui.is_sizing_pass() || ui.ctx().will_discard() || !ui.is_visible() {
                None
            } else {
                let frame = ui.ctx().cumulative_frame_nr();
                ui.ctx().data_mut(|d| {
                    let mut popup = d.get_temp::<(u64, Option<LibraryStop>)>(popup_key);
                    let original = observe_stop_popup(&mut popup, frame, offer);
                    if let Some(popup) = popup {
                        d.insert_temp(popup_key, popup);
                    }
                    original
                })
            };
            ui.set_min_width(200.0);
            w::menu_spacing(ui);
            let item = |ui: &mut Ui, icon: &str, label: &str, act: MenuAct| {
                if w::menu_item(ui, t, icon, label).clicked() {
                    pick.set(Some(act));
                    ui.close();
                }
            };
            if running {
                let response = ui.push_id(("library-menu-stop", id), |ui| {
                    ui.add_enabled_ui(offer.is_some(), |ui| w::menu_item(ui, t, icons::X, LibraryStop::label(ctx.state, id))).inner
                }).inner.on_disabled_hover_text(LibraryStop::unavailable_text(ctx.state, id));
                if let Some(original) = activate_library_stop(ui, &response, offer, false) {
                    pick.set(Some(MenuAct::Stop(original)));
                    ui.close();
                }
            } else if client::STANDALONE_ARM
                && ctx.state.downloads.get(&id).is_some_and(|d| d.phase == model::DownloadPhase::Finishing)
            {
                ui.label(t!("Finishing…"));
            } else if let Some(paused) = self.downloading.get(&id) {
                if *paused {
                    item(ui, icons::PLAY, t!("Resume download"), MenuAct::ResumeDownload);
                } else {
                    item(ui, "\u{E39E}", t!("Pause download"), MenuAct::PauseDownload);
                }
                item(ui, icons::X, t!("Cancel download"), MenuAct::CancelDownload);
            } else if self.queued.contains(&id) {
                item(ui, icons::X, t!("Remove from download queue"), MenuAct::CancelDownload);
            } else if installed {
                if music {
                    item(ui, icons::FOLDER, t!("Browse local files"), MenuAct::Browse);
                } else {
                    item(ui, icons::PLAY, t!("Play"), MenuAct::Play);
                }
            } else if !music {
                item(ui, icons::DOWNLOAD, t!("Install"), MenuAct::Install);
            }
            w::menu_separator(ui, t);
            item(ui, icons::STAR, if fav { t!("Remove from favorites") } else { t!("Add to favorites") }, MenuAct::Favorite);
            item(ui, icons::EYE, if hid { t!("Unhide") } else { t!("Hide this game") }, MenuAct::Hide);
            if installed && !music {
                let manage = w::submenu_item(ui, t, icons::GEAR, t!("Manage"));
                SubMenu::new().show(ui, &manage, |ui| {
                    ui.set_min_width(200.0);
                    w::menu_spacing(ui);
                    item(ui, icons::DESKTOP, t!("Add desktop shortcut"), MenuAct::Shortcut);
                    item(ui, icons::FOLDER, t!("Browse local files"), MenuAct::Browse);
                    #[cfg(not(windows))]
                    if ctx.local.games.iter().find(|g| g.app_id == id).and_then(|g| local::compat::prefix_dir(&g.install_dir, id)).is_some() {
                        item(ui, icons::FOLDER, t!("Browse Proton prefix"), MenuAct::BrowsePrefix);
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        let before = self.game_plugin_wrappers(id);
                        let mut choice = before;
                        let plugins = w::submenu_item(ui, t, icons::PLUGS, t!("Plugins"));
                        SubMenu::new().show(ui, &plugins, |ui| choice.edit(ui));
                        if choice != before { self.set_game_plugin_wrappers(id, choice); }
                    }
                    item(ui, icons::SHIELD, t!("Verify game files"), MenuAct::Verify);
                    item(ui, icons::DRIVES, t!("Move install folder…"), MenuAct::Move);
                    item(ui, icons::PACKAGE, t!("Back up game files…"), MenuAct::Backup);
                    item(ui, icons::RESTORE, t!("Restore game backup…"), MenuAct::Restore);
                    #[cfg(not(windows))]
                    proton_submenu(ui, t, ctx, id);
                    w::menu_separator(ui, t);
                    if w::menu_item_tinted(ui, t, icons::TRASH, t!("Uninstall…"), Some(t.danger)).clicked() {
                        pick.set(Some(MenuAct::Uninstall));
                        ui.close();
                    }
                });
            } else if !installed && !music {
                item(ui, icons::RESTORE, t!("Restore game backup…"), MenuAct::Restore);
            }
            if !self.hide_collections {
                let add = w::submenu_item(ui, t, icons::STACK, t!("Add to collection"));
                SubMenu::new().show(ui, &add, |ui| {
                    ui.set_min_width(200.0);
                    w::menu_spacing(ui);
                    for (i, c) in self.collections.iter().enumerate() {
                        let on = c.games.contains(&id);
                        if w::menu_item(ui, t, if on { icons::CHECK } else { "" }, &c.name).clicked() {
                            pick.set(Some(MenuAct::ToggleCollection(i)));
                            ui.close();
                        }
                    }
                    if !self.collections.is_empty() {
                        w::menu_separator(ui, t);
                    }
                    item(ui, icons::PLUS, t!("New collection…"), MenuAct::NewCollection);
                });
            }
            w::menu_separator(ui, t);
            item(ui, icons::STORE, t!("Store page"), MenuAct::Store);
            item(ui, icons::INFO, t!("Get help with this game"), MenuAct::Help);
            if !music {
                item(ui, icons::SLIDERS, t!("Properties…"), MenuAct::Properties);
            }
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !popup_open.get() || pick.get().is_some() {
            let _ = resp.ctx.data_mut(|d| d.remove_temp::<(u64, Option<LibraryStop>)>(popup_key));
        }
        if let Some(act) = pick.get() {
            self.menu_request = Some((id, act));
        }
    }

    fn apply_menu(&mut self, ctx: &mut Ctx, id: AppId, act: MenuAct) {
        let local = ctx.local.games.iter().find(|g| g.app_id == id).cloned();
        let music = is_soundtrack_app(ctx, id);
        match act {
            MenuAct::Play => {
                if !music {
                    if let Some(g) = local {
                        let args = self.launch_args_for(id);
                        self.launch_or_notice(ctx, id, g.install_dir.clone(), args);
                    }
                }
            }
            MenuAct::Stop(original) => {
                if let Some(command) = original.command(ctx.state) {
                    ctx.send(command);
                }
            }
            MenuAct::PauseDownload => ctx.send(Command::PauseDownload { app_id: id }),
            MenuAct::ResumeDownload => ctx.send(Command::ResumeDownload { app_id: id }),
            MenuAct::CancelDownload => ctx.send(Command::CancelDownload { app_id: id }),
            MenuAct::Install => self.open_install_dialog(ctx, id),
            MenuAct::Favorite => {
                if !self.favorites.remove(&id) {
                    self.favorites.insert(id);
                }
                self.bump_collections_rev();
            }
            MenuAct::Hide => {
                if !self.hidden.remove(&id) {
                    self.hidden.insert(id);
                }
                self.bump_collections_rev();
            }
            MenuAct::Shortcut => {
                if !music {
                    if let Some(g) = local {
                        self.add_shortcut(ctx, id, &g);
                    }
                }
            }
            MenuAct::Browse => {
                if let Some(g) = local {
                    let dir = if music { soundtrack_browse_dir(ctx, id, &g) } else { g.install_dir.clone() };
                    local::open_folder(&dir);
                }
            }
            #[cfg(not(windows))]
            MenuAct::BrowsePrefix => {
                if let Some(dir) = local.and_then(|g| local::compat::prefix_dir(&g.install_dir, id)) {
                    local::open_folder(&dir);
                }
            }
            MenuAct::Verify => {
                if !music {
                    if let Some(g) = local {
                        self.start_verify(ctx, &g);
                    }
                }
            }
            MenuAct::Move => {
                if !music {
                    if let Some(g) = local {
                        let name = ctx.state.app_name(id).map(String::from).unwrap_or_else(|| g.name.clone());
                        self.storage_dialog = Some(super::storage_ui::StorageDialog::Move(super::storage_ui::MoveDialog::new(g, name, ctx)));
                    }
                }
            }
            MenuAct::Backup => {
                if !music {
                    if let Some(g) = local {
                        let name = ctx.state.app_name(id).map(String::from).unwrap_or_else(|| g.name.clone());
                        self.storage_dialog = Some(super::storage_ui::StorageDialog::Backup(super::storage_ui::BackupDialog::new(g, name)));
                    }
                }
            }
            MenuAct::Restore => {
                if music {
                    ctx.toast(soundtrack_notice());
                } else {
                    self.storage_dialog = Some(super::storage_ui::StorageDialog::Restore(super::storage_ui::RestoreDialog::new(ctx)));
                }
            }
            MenuAct::Uninstall => {
                if !music {
                    self.selected = Some(id);
                    self.custom_selected = None;
                    self.plugin_selected = None;
                    if let Some(g)=local.as_ref(){self.open_classic_uninstall(ctx,g);}
                }
            }
            MenuAct::Store => ctx.navigate("store", Some(format!("app:{id}"))),
            MenuAct::Help => ctx.navigate("support", Some(format!("game:{id}"))),
            MenuAct::Properties => {
                if music {
                    ctx.toast(soundtrack_notice());
                } else {
                    self.props = Some(props::Props { app: id, tab: props::PropTab::General, ..Default::default() });
                }
            }
            MenuAct::ToggleCollection(i) => {
                if let Some(c) = self.collections.get_mut(i) {
                    if !c.games.remove(&id) {
                        c.games.insert(id);
                        ctx.toast(t!("Added to {name}", name = c.name));
                    }
                    self.bump_collections_rev();
                }
            }
            MenuAct::NewCollection => self.naming = Some((None, String::new(), Some(id))),
        }
    }

    /// Put a just-installed game on the desktop, if the install asked for it.
    /// Runs from the download event, so it works whatever page is open.
    fn shortcut_for_finished(&mut self, ctx: &mut Ctx, id: AppId) {
        let Some(library) = self.shortcut_after_install.remove(&id) else { return };
        // A soundtrack is not a game to launch later from a desktop shortcut.
        if is_soundtrack_app(ctx, id) {
            return;
        }
        let owned = ctx.state.apps.as_ref().and_then(|a| a.get(&id));
        let name = owned.map(|o| o.name.clone()).or_else(|| ctx.local.games.iter().find(|g| g.app_id == id).map(|g| g.name.clone())).unwrap_or_else(|| id.to_string());
        let folder = owned.map(|o| o.install_dir.clone()).filter(|d| !d.is_empty()).unwrap_or_else(|| name.clone());
        let dir = library.join("steamapps").join("common").join(folder);
        match crate::links::desktop_shortcut(id, &name, crate::links::game_icon(owned, &dir)) {
            Ok(_) => ctx.toast(t!("Shortcut added to your desktop")),
            Err(e) => ctx.toast(t!("Couldn't add a desktop shortcut: {error}", error = e)),
        }
    }

    pub fn new(rt: tokio::runtime::Handle, egui: egui::Context, flags: super::settings::SharedFlags, layout: SharedLibraryLayout) -> Self {
        let gate = flags.lock().ok().map(|f| f.auto_updates).unwrap_or(false);
        Self { rt: Some(rt), egui: Some(egui), tile: 160.0, flags: Some(flags), layout: Some(layout),
            default_auto_updates: super::settings::inherited_update_default(gate, None), ..Default::default() }
    }

    pub(crate) fn global_update_default_review(&self) -> super::settings::UpdateDefaultReview {
        super::settings::UpdateDefaultReview { automatic: self.default_auto_updates, revision: self.default_update_revision }
    }

    pub(crate) fn compare_global_update_default(&mut self, expected: super::settings::UpdateDefaultReview, desired: bool) -> bool {
        if self.global_update_default_review() != expected { return false; }
        if desired != self.default_auto_updates {
            // Publish revocations before confirming the edit. Only pending
            // selections are visited, and an explicit allow survives default-off.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.auto_queued.retain_pending(|_, _, app|
                Self::automatic_update_intent(self.games.get(&app).map_or(0, |s| s.auto_update), desired));
            self.default_auto_updates = desired;
            self.default_update_revision = self.default_update_revision.wrapping_add(1);
        }
        self.default_auto_updates == desired
    }

    fn restore_update_preferences(&mut self, saved: &Saved, legacy_gate: bool) {
        let desired = super::settings::inherited_update_default(legacy_gate, saved.default_auto_updates);
        // Evaluate the complete replaced pair, not a momentary combination
        // of the old per-game map and the new inherited default.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.auto_queued.retain_pending(|_, _, app|
            Self::automatic_update_intent(saved.games.get(&app).map_or(0, |s| s.auto_update), desired)
                && self.games.get(&app).map_or("", |s| s.branch.as_str())
                    == saved.games.get(&app).map_or("", |s| s.branch.as_str()));
        self.default_auto_updates = desired;
        // A reread retires the review even when settings are unchanged.
        self.default_update_revision = self.default_update_revision.wrapping_add(1);
        if self.games.iter().any(|(id, value)| value.auto_update != saved.games.get(id).map_or(0, |s| s.auto_update))
            || saved.games.iter().any(|(id, value)| value.auto_update != self.games.get(id).map_or(0, |s| s.auto_update))
        {
            self.auto_update_revision = self.auto_update_revision.wrapping_add(1);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn auto_update_rules(&self, state: &client::State, flags: super::settings::AppFlags) -> Option<AutoUpdateRules> {
        let owner = crate::offline_ui::session_owner(state)?;
        if owner == 0 || self.account != Some(owner) || !state.online() || state.launch_epoch == 0
            || state.apps.is_none() || !state.held.catalog_ready || state.held.unreadable
        {
            return None;
        }
        Some(AutoUpdateRules { owner, epoch: state.launch_epoch, gate: flags.auto_updates,
            inherited: self.default_auto_updates, window: flags.auto_window, per_game_revision: self.auto_update_revision })
    }

    /// Settings > Library > "Show What's new" (on unless turned off).
    fn whats_new_enabled(&self) -> bool {
        self.flags.as_ref().is_none_or(|f| f.lock().unwrap().show_whats_new)
    }

    fn set_whats_new_enabled(&self, enabled: bool) {
        if let Some(flags) = &self.flags {
            flags.lock().unwrap().show_whats_new = enabled;
        }
    }

    // Keep ties in discovery order and keep each library paired with its app.
    fn prioritize_updates(&self, due: &mut [(AppId, std::path::PathBuf)]) {
        due.sort_by_key(|(id, _)| self.games.get(id).is_none_or(|s| s.auto_update != 2));
    }

    /// Four persisted policies have distinct intent, independently of the
    /// dispatcher's global transfer admission and recovery safeguards.
    fn automatic_update_intent(mode: u8, inherited: bool) -> bool {
        match mode { 0 => inherited, 1 => false, 2 | 3 => true, _ => false }
    }

    fn automatic_update_admitted(gate: bool, mode: u8, inherited: bool) -> bool {
        gate && Self::automatic_update_intent(mode, inherited)
    }

    /// Like Steam: queue games that need an update. The global transfer gate
    /// is still required here and in the actor; an explicit setting is not a
    /// manual install or permission to bypass that gate.
    fn auto_update(&mut self, ctx: &mut Ctx) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // Preserve the event trigger, but consume it in the existing
            // end-of-frame tick after the app's gate publisher has run.
            let _ = ctx;
            self.auto_update_schedule.event_requested = true;
            if let Some(egui) = &self.egui { egui.request_repaint(); }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        self.auto_update_for_trigger(ctx, true);
    }

    fn auto_update_for_trigger(&mut self, ctx: &mut Ctx, explicit_event: bool) {
        let flags = self.flags.as_ref().and_then(|f| f.lock().ok().map(|f| *f));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let now = std::time::SystemTime::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let rules = flags.and_then(|flags| self.auto_update_rules(ctx.state, flags));
            let event = std::mem::take(&mut self.auto_update_schedule.event_requested);
            if !self.auto_update_schedule.should_scan(rules, now, explicit_event || event) {
                if self.auto_update_schedule.pending_scan
                    && let Some(egui) = &self.egui
                {
                    // One frame after a real change, never a periodic poll.
                    egui.request_repaint();
                }
                return;
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if !explicit_event { return; }
        let Some(flags) = flags else { return };
        if !flags.auto_updates || ctx.state.apps.is_none() {
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // Same local-window test and existing hour-boundary wake, no
            // additional timer, OS alarm or scan when the rules are unchanged.
            if let Some(window) = flags.auto_window {
                let (hm, seconds) = crate::bigpicture::system::local_clock_hm();
                if !super::downloads::admits_update(Some(window), &hm) {
                    if let Some(delay) = super::downloads::next_update_check(window, &hm, seconds) {
                        let wait = std::time::Duration::from_secs(delay);
                        self.auto_update_schedule.deadline = now.checked_add(wait);
                        if let Some(egui) = &self.egui {
                            egui.request_repaint_after(wait);
                        }
                    } else { return; }
                    // A genuine scheduler discovery may prepare exact eligible
                    // releases, but only the actor can arm their individual timers.
                    // A permission window alone still has no per-game deadline.
                }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mut due: Vec<(AppId, std::path::PathBuf)> = {
            let inventory = if !ctx.local.installations.is_empty() {
                &ctx.local.installations
            } else {
                &ctx.local.games
            };
            let mut app_ids: Vec<AppId> = Vec::new();
            for g in ctx.local.games.iter().chain(inventory.iter()) {
                if !app_ids.contains(&g.app_id) {
                    app_ids.push(g.app_id);
                }
            }
            let probe_now = std::time::Instant::now();
            let mut volume_ids: HashMap<&std::path::Path, local::odin_storage::LibraryId> =
                HashMap::new();
            for g in inventory {
                if !volume_ids.contains_key(g.library.as_path())
                    && let Ok(vol) = local::odin_storage::scanned_library(&g.library)
                {
                    volume_ids.insert(g.library.as_path(), vol);
                }
            }
            let volume_of = |root: &std::path::Path| {
                volume_ids.get(root).map(copy_update_plans::volume_witness)
            };
            let mut selected_due = Vec::new();
            for id in app_ids {
                // Soundtracks are not games to update through the game pipeline.
                if is_soundtrack_app(ctx, id) {
                    continue;
                }
                if !Self::automatic_update_admitted(
                    flags.auto_updates,
                    self.games.get(&id).map_or(0, |s| s.auto_update),
                    self.default_auto_updates,
                ) {
                    continue;
                }
                if ctx.state.download_queue.contains(&id)
                    || ctx.state.held.has(id)
                    || ctx.state.held.unreadable
                    || ctx.state.downloads.get(&id).is_some_and(|d| {
                        !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)
                    })
                {
                    continue;
                }
                let preferred = ctx.local.games.iter().find(|g| g.app_id == id);
                let selected_branch = self
                    .games
                    .get(&id)
                    .map(|s| s.branch.as_str())
                    .unwrap_or("");
                let app = ctx.state.apps.as_ref().and_then(|a| a.get(&id));
                let has_skip = ctx.state.held.has_skip(id);
                let mut read_build = |g: &InstalledGame| -> Option<(u64, String)> {
                    if let Some(observed) = self.download_builds.get_fresh(
                        ctx.state.steam_id,
                        ctx.state.launch_epoch,
                        g,
                        probe_now,
                    ) {
                        return Some(observed.clone());
                    }
                    // Read disk manifest only when required for branch/skip safety;
                    // never perform blanket blocking disk I/O across every installed app.
                    if (g.state == model::InstallState::UpdateRequired
                        && (!selected_branch.is_empty() || has_skip))
                        || (g.state == model::InstallState::Installed && has_skip)
                    {
                        Some(local::manage::installed_build(g))
                    } else {
                        None
                    }
                };
                let is_skipped = |branch: &str, build_id: u64| {
                    let release = client::download::auto_guard::Release {
                        branch: branch.to_owned(),
                        build_id,
                    };
                    ctx.state.held.skip_auto(id, Some(&release))
                };
                if let Some(chosen) = copy_update_plans::select_automatic_update_copy(
                    inventory,
                    preferred,
                    &ctx.local.libraries,
                    &ctx.local.incomplete_scans,
                    id,
                    selected_branch,
                    app,
                    true,
                    true,
                    &volume_of,
                    &mut read_build,
                    &is_skipped,
                )
                .selected()
                {
                    selected_due.push((id, chosen.library.clone()));
                }
            }
            selected_due
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let mut due: Vec<(AppId, std::path::PathBuf)> = ctx
            .local
            .games
            .iter()
            // Soundtracks are not games to update through the game pipeline.
            .filter(|g| !is_soundtrack_app(ctx, g.app_id))
            .filter(|g| g.state == model::InstallState::UpdateRequired)
            .filter(|g| Self::automatic_update_admitted(flags.auto_updates,
                self.games.get(&g.app_id).map_or(0, |s| s.auto_update), self.default_auto_updates))
            .filter(|g| !ctx.state.download_queue.contains(&g.app_id))
            .filter(|g| !ctx.state.downloads.contains_key(&g.app_id) && self.auto_queued.insert(g.app_id))
            .map(|g| (g.app_id, g.library.clone()))
            .collect();
        self.prioritize_updates(&mut due);
        for (id, lib) in due {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.queue_install_as(ctx, id, Some(lib), String::new(), None, true, None);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            self.queue_install(ctx, id, Some(lib));
        }
    }

    fn filtered<'a>(&self, ctx: &'a Ctx) -> Vec<Entry<'a>> {
        let mut items = entries(ctx.state, ctx.local);
        let query = crate::bigpicture::LibraryQuery::new(&self.search);
        let aliases = (!query.is_empty() && ctx.state.account != "demo")
            .then(|| crate::bigpicture::search_rank::library_copy_aliases(ctx.state, ctx.local));
        let names = |id| aliases.as_ref().and_then(|m| m.get(&id)).map(Vec::as_slice).unwrap_or_default();
        let filter_history = self.filter == Filter::Playing || self.adv.play.iter().any(|p| *p >= 2);
        let history = ListHistory::new(ctx.state, &ctx.local.accounts,
            !query.is_empty() || filter_history || matches!(self.sort, Sort::Recent | Sort::Playtime));
        items.retain(|e| {
            let played = filter_history.then(|| history.get(e));
            query.matches_title_or_aliases(e.name, names(e.app_id))
                && match self.filter {
                    Filter::All => true,
                    Filter::Installed => e.installed.is_some(),
                    Filter::Playing => played.as_ref().is_some_and(|h| h.last.is_some()),
                    Filter::Favorites => self.favorites.contains(&e.app_id),
                    Filter::Collection(i) => self.collections.get(i).is_some_and(|c| c.games.contains(&e.app_id)),
                }
                && if self.hidden_only {
                    self.hidden.contains(&e.app_id)
                } else {
                    self.show_hidden || !self.hidden.contains(&e.app_id)
                }
                && self.adv_match_kind(e, played.and_then(|h| h.minutes).unwrap_or(0), is_soundtrack_app(ctx, e.app_id))
        });
        history.sort(&mut items, self.sort);
        crate::bigpicture::search_rank::rank_filtered_entries_with_aliases(&self.search, &mut items,
            |e| (e.app_id, e.name, e.installed.is_some(), history.get(e).last.unwrap_or(0)), names);
        items
    }

    /// Whether a game passes the advanced filters.
    #[cfg(test)]
    fn adv_match(&self, e: &Entry, minutes: u64) -> bool {
        let music = super::is_soundtrack_entry(e.owned, e.installed);
        self.adv_match_kind(e, minutes, music)
    }

    fn adv_match_kind(&self, e: &Entry, minutes: u64, music: bool) -> bool {
        let f = &self.adv;
        let o = e.owned;
        // Like Steam, the library lists games unless other types are picked
        // in the filters: no dedicated servers, SDKs, tools or soundtracks.
        // (Games without app info, e.g. non-Steam ones, always show.)
        if self.soundtracks_only {
            if !music {
                return false;
            }
        } else if f.kinds.is_empty() && (music || o.is_some_and(|o| !is_game_kind(&o.kind))) {
            return false;
        }
        if f.count() == 0 {
            return true;
        }
        let play_ok = f.play.is_empty()
            || f.play.iter().any(|p| match p {
                0 => e.installed.is_some(),
                1 => e.installed.is_none(),
                2 => minutes > 0,
                _ => minutes == 0,
            });
        let kind_ok = self.soundtracks_only
            || f.kinds.is_empty()
            || o.is_some_and(|o| f.kinds.contains(&o.kind))
            || (o.is_none() && e.installed.is_some_and(|g| f.kinds.contains(local::install_kind(g))))
            || (music && f.kinds.contains(local::MUSIC_KIND));
        let genre_ok = f.genres.is_empty() || o.is_some_and(|o| o.genres.iter().any(|g| f.genres.contains(g)));
        let feature_ok = f.features.is_empty() || o.is_some_and(|o| f.features.iter().all(|c| o.categories.contains(c)));
        let deck_ok = f.deck.is_empty() || f.deck.contains(&o.map(|o| o.deck).unwrap_or(0));
        play_ok && kind_ok && genre_ok && feature_ok && deck_ok
    }

    /// The filter popup, like Steam's library filters.
    fn adv_panel(&mut self, ui: &mut Ui, t: &Theme, ctx: &Ctx) {
        // Only offer what this library has.
        let apps: Vec<&model::OwnedApp> = ctx.state.apps.as_ref().map(|a| a.values().filter(|a| !a.is_dlc()).collect()).unwrap_or_default();
        let has_genre = |g: u32| apps.iter().any(|a| a.genres.contains(&g));
        let has_feature = |c: u32| apps.iter().any(|a| a.categories.contains(&c));
        let mut kinds: Vec<String> = apps.iter().map(|a| a.kind.clone()).filter(|k| !k.is_empty()).collect();
        kinds.sort();
        kinds.dedup();
        let group = |ui: &mut Ui, title: &str| {
            ui.add_space(6.0);
            ui.label(w::caption_text(t, title));
        };
        let f = &mut self.adv;
        ui.horizontal(|ui| {
            ui.label(w::text_bold(t!("Filters"), 15.0, t.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if f.count() > 0 && ui.link(w::text(t!("Clear all"), 12.5, t.accent)).clicked() {
                    *f = AdvFilters::default();
                }
            });
        });
        // Checkboxes in columns, compact enough to fit the window.
        {
            group(ui, t!("Play state"));
            let play = [(0u8, t!("Ready to play")), (1, t!("Not installed")), (2, t!("Played")), (3, t!("Never played"))];
            if let Some(i) = check_grid(ui, t, "f-play", 4, play.iter().map(|(v, l)| (f.play.contains(v), l.to_string()))) {
                let v = play[i].0;
                if !f.play.remove(&v) {
                    f.play.insert(v);
                }
            }
            group(ui, t!("Type"));
            let kind_label = |k: &str| match k {
                "game" => t!("Games").to_string(),
                "application" => t!("Software").to_string(),
                "tool" => t!("Tools").to_string(),
                "demo" => t!("Demos").to_string(),
                "music" => t!("Soundtracks").to_string(),
                other => other.to_string(),
            };
            if let Some(i) = check_grid(ui, t, "f-kind", 5, kinds.iter().map(|k| (f.kinds.contains(k), kind_label(k)))) {
                let k = &kinds[i];
                if !f.kinds.remove(k) {
                    f.kinds.insert(k.clone());
                }
            }
            group(ui, t!("Genre"));
            let genres: Vec<&(u32, &str)> = GENRES.iter().filter(|(g, _)| has_genre(*g)).collect();
            if let Some(i) = check_grid(ui, t, "f-genre", 3, genres.iter().map(|(g, l)| (f.genres.contains(g), i18n::tr_dyn(l).to_string()))) {
                let g = genres[i].0;
                if !f.genres.remove(&g) {
                    f.genres.insert(g);
                }
            }
            group(ui, t!("Features"));
            let features: Vec<&(u32, &str)> = FEATURES.iter().filter(|(c, _)| has_feature(*c)).collect();
            if let Some(i) = check_grid(ui, t, "f-feature", 3, features.iter().map(|(c, l)| (f.features.contains(c), i18n::tr_dyn(l).to_string()))) {
                let c = features[i].0;
                if !f.features.remove(&c) {
                    f.features.insert(c);
                }
            }
            if let Some(notice) = crate::bigpicture::remote_play::filter_notice(&f.features) {
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(notice, 12.0, t.text_dim)).wrap());
            }
            group(ui, compat_label::steam_deck_filter_heading());
            let deck = [(3u8, t!("Verified")), (2, t!("Playable")), (1, t!("Unsupported")), (0, t!("Unknown"))];
            if let Some(i) = check_grid(ui, t, "f-deck", 4, deck.iter().map(|(v, l)| (f.deck.contains(v), l.to_string()))) {
                let v = deck[i].0;
                if !f.deck.remove(&v) {
                    f.deck.insert(v);
                }
            }
            ui.label(w::text(compat_label::odin3_compatibility_disclaimer(), 11.5, t.text_dim));
        }
    }

    fn sidebar_groups<'a>(
        &self,
        items: &'a [Entry<'a>],
        ctx: &Ctx,
        group_by: themes::LibraryGrouping,
        rest_label: &str,
        use_collections: bool,
    ) -> Vec<SidebarGroup<'a>> {
        let history = if group_by == themes::LibraryGrouping::LastPlayed {
            let indexed = ListHistory::new(ctx.state, &ctx.local.accounts, true);
            Some(items.iter().map(|e| (e.app_id, indexed.get(e))).collect())
        } else {
            None
        };
        self.sidebar_groups_with_history(items, history.as_ref(), group_by, rest_label, use_collections)
    }

    fn sidebar_groups_with_history<'a>(
        &self,
        items: &'a [Entry<'a>],
        history: Option<&BTreeMap<AppId, crate::offline_ui::PlayHistory>>,
        group_by: themes::LibraryGrouping,
        rest_label: &str,
        use_collections: bool,
    ) -> Vec<SidebarGroup<'a>> {
        let mut groups: Vec<SidebarGroup<'a>> = Vec::new();
        if let Filter::Collection(i) = self.filter {
            let (key, label) = self
                .collections
                .get(i)
                .map(|c| (collection_key(c), c.name.clone()))
                .unwrap_or_else(|| (format!("col-idx:{i}"), String::new()));
            groups.push(SidebarGroup { key, label, collection: Some(i), games: items.iter().collect() });
            return groups;
        }
        if self.filter == Filter::Favorites {
            if !items.is_empty() {
                groups.push(SidebarGroup {
                    key: "sys:favorites".into(),
                    label: t!("Favorites").to_string(),
                    collection: None,
                    games: items.iter().collect(),
                });
            }
            return groups;
        }
        let favs: Vec<&Entry> = items.iter().filter(|e| self.favorites.contains(&e.app_id)).collect();
        if !favs.is_empty() {
            groups.push(SidebarGroup {
                key: "sys:favorites".into(),
                label: t!("Favorites").to_string(),
                collection: None,
                games: favs,
            });
        }
        if group_by == themes::LibraryGrouping::LastPlayed {
            let now = playtime_unix_now();
            let year = now.and_then(local_playtime_timestamp).map(|local| ui::calendar_date(local).0);
            let mut dated: BTreeMap<PlayedGroup, Vec<&Entry>> = BTreeMap::new();
            for e in items.iter().filter(|e| !self.favorites.contains(&e.app_id)) {
                let played = history.and_then(|h| h.get(&e.app_id));
                dated.entry(played_group(played.and_then(|h| h.last), played.is_some_and(|h| h.never),
                    now, local_playtime_timestamp)).or_default().push(e);
            }
            for (group, mut games) in dated {
                games.sort_by_key(|e| (std::cmp::Reverse(history.and_then(|h| h.get(&e.app_id)).and_then(|h| h.last)), e.name));
                let label = group.label(year);
                groups.push(SidebarGroup { key: format!("played:{label}"), label, collection: None, games });
            }
            return groups;
        }
        if use_collections && !self.collections.is_empty() {
            let filtering = !self.search.trim().is_empty() || self.filter != Filter::All || self.adv.count() > 0;
            let mut order: Vec<usize> = (0..self.collections.len()).collect();
            order.sort_by(|&a, &b| self.collections[a].name.to_lowercase().cmp(&self.collections[b].name.to_lowercase()).then(a.cmp(&b)));
            let mut categorized: HashSet<AppId> = HashSet::new();
            for i in order {
                let c = &self.collections[i];
                let games: Vec<&Entry> = items.iter().filter(|e| c.games.contains(&e.app_id)).collect();
                for e in &games {
                    categorized.insert(e.app_id);
                }
                if !games.is_empty() || !filtering {
                    groups.push(SidebarGroup {
                        key: collection_key(c),
                        label: c.name.clone(),
                        collection: Some(i),
                        games,
                    });
                }
            }
            let uncategorized: Vec<&Entry> = items.iter().filter(|e| !self.favorites.contains(&e.app_id) && !categorized.contains(&e.app_id)).collect();
            if !uncategorized.is_empty() {
                groups.push(SidebarGroup {
                    key: "sys:uncategorized".into(),
                    label: t!("Uncategorized").to_string(),
                    collection: None,
                    games: uncategorized,
                });
            }
            return groups;
        }
        let (installed, rest): (Vec<_>, Vec<_>) = items.iter().filter(|e| !self.favorites.contains(&e.app_id)).partition(|e| e.installed.is_some());
        if !installed.is_empty() {
            groups.push(SidebarGroup {
                key: "sys:installed".into(),
                label: t!("Installed").to_string(),
                collection: None,
                games: installed,
            });
        }
        if !rest.is_empty() {
            groups.push(SidebarGroup {
                key: "sys:rest".into(),
                label: rest_label.to_string(),
                collection: None,
                games: rest,
            });
        }
        groups
    }

    fn search_group_id(&self, ui: &Ui, key: &str) -> egui::Id {
        ui.make_persistent_id(("library-search-group", self.search.trim(), key))
    }

    fn is_group_open(&self, ui: &Ui, key: &str, searching: bool) -> bool {
        if searching {
            // Search results start expanded without losing the normal list's collapse choices.
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), self.search_group_id(ui, key), true).is_open()
        } else {
            !self.collapsed_groups.contains(key)
        }
    }

    fn toggle_group(&mut self, ui: &Ui, key: &str, searching: bool) {
        if searching {
            let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), self.search_group_id(ui, key), true);
            state.toggle(ui);
            state.store(ui.ctx());
        } else if !self.collapsed_groups.remove(key) {
            self.collapsed_groups.insert(key.to_string());
        }
    }

    fn set_all_groups_open(&mut self, ui: &Ui, keys: &[String], open: bool, searching: bool) {
        if searching {
            for key in keys {
                let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), self.search_group_id(ui, key), true);
                state.set_open(open);
                state.store(ui.ctx());
            }
        } else if open {
            for key in keys {
                self.collapsed_groups.remove(key);
            }
        } else {
            for key in keys {
                self.collapsed_groups.insert(key.clone());
            }
        }
    }

    fn delete_collection(&mut self, index: usize) {
        if index >= self.collections.len() {
            return;
        }
        let removed = self.collections.remove(index);
        self.bump_collections_rev();
        self.collapsed_groups.remove(&collection_key(&removed));
        match self.filter {
            Filter::Collection(j) if j == index => self.filter = Filter::All,
            Filter::Collection(j) if j > index => self.filter = Filter::Collection(j - 1),
            _ => {}
        }
        match self.collections_view {
            Some(CollectionsView::Detail(j)) if j == index => self.collections_view = Some(CollectionsView::Overview),
            Some(CollectionsView::Detail(j)) if j > index => self.collections_view = Some(CollectionsView::Detail(j - 1)),
            _ => {}
        }
    }

    fn return_home(&mut self) {
        self.selected = None;
        self.custom_selected = None;
        self.plugin_selected = None;
        self.collections_view = None;
        self.hidden_only = false;
        self.soundtracks_only = false;
        self.news_view = false;
        if matches!(self.filter, Filter::Collection(_)) {
            self.filter = Filter::All;
        }
    }

    fn toggle_collections_overview(&mut self) {
        if self.hide_collections {
            return;
        }
        self.selected = None;
        self.custom_selected = None;
        self.plugin_selected = None;
        self.collections_view = if self.collections_view == Some(CollectionsView::Overview) {
            None
        } else {
            Some(CollectionsView::Overview)
        };
    }

    fn add_game_to_collection(&mut self, index: usize, app_id: AppId, ctx: &mut Ctx) {
        let Some(c) = self.collections.get_mut(index) else { return };
        if c.games.insert(app_id) {
            let name = c.name.clone();
            self.bump_collections_rev();
            ctx.toast(t!("Added to {name}", name = name));
        }
    }

    /// Check whether a game dragged from the sidebar is hovering or dropped on `rect`.
    fn check_drop_on_rect(&mut self, ui: &Ui, rect: Rect) -> (bool, Option<AppId>) {
        if self.dragging_game.is_none() {
            return (false, None);
        }
        let hovered = ui.ctx().pointer_latest_pos().is_some_and(|p| rect.contains(p));
        let released = !ui.input(|i| i.pointer.any_down());
        if hovered && released {
            (true, self.dragging_game.take().map(|(id, _)| id))
        } else {
            (hovered, None)
        }
    }

    /// Floating pill following the pointer while dragging a game from the sidebar.
    fn paint_drag_preview(&mut self, ui: &Ui, t: &Theme, ctx: &Ctx) {
        let Some((app_id, name)) = self.dragging_game.clone() else { return };
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) || !ui.input(|i| i.pointer.any_down()) {
            self.dragging_game = None;
            return;
        }
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        let Some(pos) = ui.ctx().pointer_latest_pos() else { return };
        let icon_url = ctx.state.apps.as_ref().and_then(|a| a.get(&app_id)).and_then(|o| o.icon.as_deref()).map(|h| art::icon(app_id, h));
        let header = art::header(app_id);
        egui::Area::new(egui::Id::unique("library-drag-game-preview"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .fixed_pos(pos + vec2(14.0, 12.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(t.raised)
                    .stroke(Stroke::new(1.5, t.accent))
                    .corner_radius(t.corner_small())
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let (icon_rect, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                            let urls: Vec<&str> = icon_url.as_deref().into_iter().chain([header.as_str()]).collect();
                            if !w::paint_cover_first(ui, icon_rect, &urls, CornerRadius::same(3)) {
                                ui.painter().rect_filled(icon_rect, CornerRadius::same(3), t.surface_hover);
                            }
                            ui.label(w::text_medium(short(&name, 32), 13.0, t.text));
                        });
                    });
            });
    }

    fn apply_group_menu(&mut self, ui: &Ui, act: Option<GroupMenuAct>, all_keys: &[String], searching: bool) {
        match act {
            Some(GroupMenuAct::Rename(i)) => {
                if let Some(c) = self.collections.get(i) {
                    self.naming = Some((Some(i), c.name.clone(), None));
                }
            }
            Some(GroupMenuAct::Delete(i)) => self.delete_collection(i),
            Some(GroupMenuAct::CollapseAll) => self.set_all_groups_open(ui, all_keys, false, searching),
            Some(GroupMenuAct::ExpandAll) => self.set_all_groups_open(ui, all_keys, true, searching),
            None => {}
        }
    }

    fn sidebar(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        ui.horizontal(|ui| {
            let home = home_button(
                ui,
                t,
                self.selected.is_none()
                    && self.custom_selected.is_none()
                    && self.plugin_selected.is_none()
                    && self.collections_view.is_none(),
                ui.available_width() - 46.0,
            );
            if home.clicked() {
                self.return_home();
            }
            if w::icon_button(ui, t, icons::PLUS, t!("Add a non-Steam game"), false, 0).clicked() {
                self.editing_shortcut = None;
                self.adding = Some(CustomGame::default());
            }
        });
        ui.add_space(8.0);
        if self.hidden_only || self.soundtracks_only {
            let label = if self.hidden_only { t!("Showing: Hidden Games") } else { t!("Showing: Soundtracks") };
            ui.horizontal(|ui| {
                ui.label(w::text_medium(label, 12.0, t.accent));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, icons::X, t!("Back to Library"), false, 0).clicked() {
                        self.return_home();
                    }
                });
            });
            ui.add_space(4.0);
        }
        let width = ui.available_width() - 6.0;
        w::search(ui, t, &mut self.search, t!("Search games"), width);
        ui.add_space(6.0);
        // The chips fill the search box's width (the Filters + Collections row
        // below aligns its split with the Installed / ★ split above).
        let chips = [(Filter::All, t!("All")), (Filter::Installed, t!("Installed")), (Filter::Favorites, icons::STAR), (Filter::Playing, t!("Played"))];
        let gap = 6.0;
        // Collections (only when turned on in Settings → Library).
        if self.hide_collections && matches!(self.filter, Filter::Collection(_)) {
            self.filter = Filter::All;
        }
        let n = self.adv.count();
        let filters_label = if n > 0 { format!("{}  {} ({n})", icons::FUNNEL, t!("Filters")) } else { format!("{}  {}", icons::FUNNEL, t!("Filters")) };
        let collections_label = format!("{}  {}", icons::GRID, t!("Collections"));
        let top_nat = [
            w::chip_width(ui, chips[0].1),
            w::chip_width(ui, chips[1].1),
            w::chip_width(ui, chips[2].1),
            w::chip_width(ui, chips[3].1),
        ];
        let bottom_nat = (!self.hide_collections).then(|| [w::chip_width(ui, &filters_label), w::chip_width(ui, &collections_label)]);
        let (top_widths, bottom_widths) = sidebar_filter_widths(top_nat, bottom_nat, width, gap);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(gap, gap);
            for (i, (f, label)) in chips.into_iter().enumerate() {
                let r = if let Some(tw) = top_widths {
                    w::wide_chip(ui, t, label, self.filter == f, tw[i])
                } else {
                    w::chip(ui, t, label, self.filter == f)
                };
                if r.clicked() {
                    self.filter = f;
                }
            }
        });
        ui.add_space(gap - ui.spacing().item_spacing.y);
        // Steam-style filters in a popup, paired with clickable "Collections" button when collections are on.
        let filters_resp = if self.hide_collections {
            w::wide_chip(ui, t, &filters_label, n > 0, width)
        } else if let Some([fw, cw]) = bottom_widths {
            let mut f_resp = None;
            let mut c_resp = None;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(gap, gap);
                f_resp = Some(w::wide_chip(ui, t, &filters_label, n > 0, fw));
                c_resp = Some(w::wide_chip(ui, t, &collections_label, self.collections_view.is_some(), cw));
            });
            if c_resp.unwrap().on_hover_text(t!("Manage your collections")).clicked() {
                self.toggle_collections_overview();
            }
            f_resp.unwrap()
        } else {
            let mut row = Vec::new();
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing = vec2(gap, gap);
                let labels = [
                    (filters_label.clone(), n > 0),
                    (collections_label.clone(), self.collections_view.is_some()),
                ];
                row = chip_rows(ui, t, &labels, width, gap);
            });
            if row[1].clone().on_hover_text(t!("Manage your collections")).clicked() {
                self.toggle_collections_overview();
            }
            row.swap_remove(0)
        };
        egui::Popup::from_toggle_button_response(&filters_resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(720.0)
            .show(|ui| self.adv_panel(ui, t, ctx));
        ui.add_space(8.0);
        let items = self.filtered(ctx);
        let searching = !self.search.trim().is_empty();
        let shortcuts = self.matching_shortcuts();
        let plugin_shortcuts = self.matching_plugin_shortcuts();
        let groups = self.sidebar_groups(&items, ctx, themes::LibraryGrouping::Installed, t!("Not installed"), !self.hide_collections);
        let mut all_keys: Vec<String> = groups.iter().map(|g| g.key.clone()).collect();
        if !shortcuts.is_empty() || !plugin_shortcuts.is_empty() {
            all_keys.push("sys:non_steam".into());
        }
        let total_groups = all_keys.len();
        let mut group_act: Option<GroupMenuAct> = None;
        let mut drop_add: Option<(usize, AppId)> = None;
        if ctx.state.apps.is_none() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0).color(t.accent));
                ui.label(w::text(t!("Loading owned games…"), 12.0, t.text_faint));
            });
        }
        egui::ScrollArea::vertical().id_salt("lib-side").auto_shrink([false, false]).show(ui, |ui| {
            if items.is_empty() && ctx.state.apps.is_none() {
                for i in 0..10 {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width() - 6.0, 30.0), Sense::hover());
                    w::skeleton(ui, t, Rect::from_min_size(r.min + vec2(6.0, 3.0), vec2(24.0, 24.0)), CornerRadius::same(4));
                    w::skeleton(ui, t, Rect::from_min_size(r.min + vec2(40.0, 9.0), vec2(80.0 + (i * 37 % 90) as f32, 12.0)), CornerRadius::same(4));
                }
            }
            for group in groups {
                let mut open = self.is_group_open(ui, &group.key, searching);
                let hresp = sidebar_group_header(ui, t, &group.label, group.games.len(), open, ui.available_width() - 6.0);
                if let Some(col_idx) = group.collection {
                    let (drop_hover, dropped) = self.check_drop_on_rect(ui, hresp.rect);
                    if drop_hover {
                        ui.painter().rect_filled(hresp.rect, t.corner_small(), t.accent.gamma_multiply(0.2));
                        ui.painter().rect_stroke(hresp.rect, t.corner_small(), Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
                    }
                    if let Some(app_id) = dropped {
                        drop_add = Some((col_idx, app_id));
                    }
                }
                if hresp.clicked() {
                    self.toggle_group(ui, &group.key, searching);
                    open = !open;
                }
                group_context_menu(&hresp, group.collection, total_groups, &mut group_act);
                if !open {
                    ui.add_space(2.0);
                    continue;
                }
                ui.add_space(2.0);
                if group.games.is_empty() && group.collection.is_some() {
                    ui.horizontal(|ui| {
                        ui.add_space(20.0);
                        ui.label(w::text(t!("Empty collection"), 12.0, t.text_faint));
                    });
                    ui.add_space(6.0);
                    continue;
                }
                ui.push_id(&group.key, |ui| {
                    for e in group.games {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width() - 6.0, 34.0), Sense::click_and_drag());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let sel = self.selected == Some(e.app_id);
                        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
                        if sel {
                            ui.painter().rect_filled(rect, t.corner_small(), t.accent.gamma_multiply(0.16));
                        } else if hover > 0.0 {
                            ui.painter().rect_filled(rect, t.corner_small(), w::mix(Color32::TRANSPARENT, t.surface, hover));
                        }
                        let icon = Rect::from_min_size(rect.min + vec2(6.0, 5.0), vec2(24.0, 24.0));
                        let url = e.owned.and_then(|o| o.icon.as_deref()).map(|h| art::icon(e.app_id, h));
                        // The big header only when the game has no icon at all.
                        let header = art::header(e.app_id);
                        let urls: Vec<&str> = url.as_deref().into_iter().chain([header.as_str()]).collect();
                        if !w::paint_cover_first(ui, icon, &urls, CornerRadius::same(4)) {
                            ui.painter().rect_filled(icon, CornerRadius::same(4), t.surface_hover);
                        }
                        let setup = setup_state(ctx, e.app_id, e.installed.is_some());
                        let busy = matches!(setup, Setup::Downloading(_) | Setup::Queued);
                        let color = if busy { t.accent } else if sel { t.text } else if e.installed.is_some() { w::mix(t.text_dim, t.text, hover) } else { t.text_faint };
                        let mut job = egui::text::LayoutJob::simple_singleline(e.name.to_owned(), w::font_medium(13.5), color);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - 50.0);
                        let galley = ui.painter().layout_job(job);
                        ui.painter().galley(pos2(icon.right() + 10.0, rect.center().y - galley.size().y / 2.0), galley, color);
                        if ctx.state.playing == Some(e.app_id) {
                            ui.painter().circle_filled(rect.right_center() - vec2(10.0, 0.0), 4.0, t.in_game);
                        }
                        // Installing: a thin bar along the bottom of the row, like Steam.
                        if let Setup::Downloading(d) = &setup {
                            let frac = d.fraction();
                            let track = Rect::from_min_max(pos2(icon.right() + 10.0, rect.bottom() - 4.0), pos2(rect.right() - 8.0, rect.bottom() - 2.0));
                            ui.painter().rect_filled(track, CornerRadius::same(1), t.raised);
                            let fill = Rect::from_min_size(track.min, vec2(track.width() * frac, track.height()));
                            ui.painter().rect_filled(fill, CornerRadius::same(1), if d.paused { t.text_faint } else { t.accent });
                        }
                        let id = e.app_id;
                        self.game_menu(t, ctx, &resp, id, e.installed.is_some(), ctx.state.playing == Some(id));
                        if resp.drag_started_by(egui::PointerButton::Primary) {
                            self.dragging_game = Some((id, e.name.to_owned()));
                        }
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.selected = Some(id);
                            self.custom_selected = None;
                            self.plugin_selected = None;
                            self.collections_view = None;
                        }
                    }
                });
                ui.add_space(8.0);
            }
            let non_steam_total = shortcuts.len() + plugin_shortcuts.len();
            if non_steam_total > 0 {
                let key = "sys:non_steam";
                let mut open = self.is_group_open(ui, key, searching);
                let hresp = sidebar_group_header(ui, t, t!("Non-Steam"), non_steam_total, open, ui.available_width() - 6.0);
                if hresp.clicked() {
                    self.toggle_group(ui, key, searching);
                    open = !open;
                }
                group_context_menu(&hresp, None, total_groups, &mut group_act);
                if open {
                    ui.add_space(2.0);
                    for (pkey, pname) in &plugin_shortcuts {
                        let sel = self.plugin_selected == Some(*pkey);
                        let r = ui.add(egui::Button::selectable(sel, w::text_medium(format!("{}   {}", icons::CONTROLLER, pname), 13.5, t.text_dim)).min_size(vec2(ui.available_width() - 6.0, 32.0)));
                        if r.clicked() {
                            self.plugin_selected = Some(*pkey);
                            self.custom_selected = None;
                            self.selected = None;
                            self.collections_view = None;
                        }
                    }
                    for &i in &shortcuts {
                        let g = &self.custom[i];
                        let sel = self.custom_selected == Some(i);
                        let r = ui.add(egui::Button::selectable(sel, w::text_medium(format!("{}   {}", icons::CONTROLLER, g.name), 13.5, t.text_dim)).min_size(vec2(ui.available_width() - 6.0, 32.0)));
                        if r.clicked() {
                            self.custom_selected = Some(i);
                            self.plugin_selected = None;
                            self.selected = None;
                            self.collections_view = None;
                        }
                    }
                    ui.add_space(8.0);
                } else {
                    ui.add_space(2.0);
                }
            }
            if !self.hidden.is_empty() {
                w::check(ui, t, &mut self.show_hidden, w::text(t!("Show hidden games"), 12.5, t.text_faint));
            }
        });
        drop(items);
        if let Some((col_idx, app_id)) = drop_add {
            self.add_game_to_collection(col_idx, app_id, ctx);
        }
        self.apply_group_menu(ui, group_act, &all_keys, searching);
    }

    fn add_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let editing = self.editing_shortcut.is_some();
        let Some(g) = &mut self.adding else { return };
        let mut close = false;
        let mut add = false;
        let mut import = false;
        let modal = ui::widgets::modal(ui.ctx(), egui::Id::unique("add-game")).show(ui.ctx(), |ui| {
            ui.set_width(500.0);
            ui.horizontal(|ui| {
                ui.label(w::text_bold(if editing { t!("Edit shortcut") } else { t!("Add a non-Steam game") }, 20.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !editing && w::button(ui, t, Some(icons::DOWNLOAD), t!("Import from Steam…"), w::Kind::Ghost, w::Size::Sm).on_hover_text(t!("The non-Steam games you added in the official Steam client")).clicked() {
                        import = true;
                    }
                });
            });
            ui.add_space(8.0);
            ui.label(w::text_medium(t!("Program"), 12.5, t.text_dim));
            ui.horizontal(|ui| {
                let hint = if cfg!(windows) { t!("Path to the game's .exe") } else { t!("Path to the game's program (Linux or Windows .exe)") };
                ui.add(egui::TextEdit::singleline(&mut g.exe).hint_text(hint).desired_width(360.0).margin(vec2(10.0, 8.0))).with_edit_menu();
                if w::button(ui, t, Some(icons::FOLDER), t!("Choose…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    if let Some(path) = choose_shortcut_program() {
                        g.exe = path.display().to_string();
                        if g.name.is_empty() {
                            g.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                        }
                    }
                }
            });
            ui.add_space(6.0);
            #[cfg(not(windows))]
            {
                ui.label(w::text_medium(t!("Working directory"), 12.5, t.text_dim));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut g.start_dir)
                        .hint_text(t!("Defaults to the program folder")).desired_width(360.0).margin(vec2(10.0, 8.0))).with_edit_menu();
                    if w::button(ui, t, Some(icons::FOLDER), t!("Choose…"), w::Kind::Secondary, w::Size::Sm).clicked()
                        && let Some(path) = rfd::FileDialog::new().pick_folder()
                    {
                        g.start_dir = path.display().to_string();
                    }
                });
                ui.add_space(6.0);
            }
            ui.label(w::text_medium(t!("Display name"), 12.5, t.text_dim));
            ui.add(egui::TextEdit::singleline(&mut g.name).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0))).with_edit_menu();
            ui.add_space(6.0);
            ui.label(w::text_medium(t!("Launch options"), 12.5, t.text_dim));
            ui.add(egui::TextEdit::singleline(&mut g.args).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0))).with_edit_menu();
            ui.add_space(6.0);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            ui.collapsing(t!("Plugins"), |ui| g.plugin_wrappers.edit(ui));
            ui.label(w::text_medium(t!("Custom cover"), 12.5, t.text_dim));
            ui.horizontal(|ui| {
                let mut cover_buf = g.custom_cover.clone().unwrap_or_default();
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut cover_buf)
                        .hint_text(t!("Optional local cover image (PNG, JPG, WebP)"))
                        .desired_width(300.0)
                        .margin(vec2(10.0, 8.0)),
                ).with_edit_menu();
                if resp.changed() {
                    g.custom_cover = (!cover_buf.trim().is_empty()).then_some(cover_buf);
                }
                if w::button(ui, t, Some(icons::FOLDER), t!("Choose…"), w::Kind::Secondary, w::Size::Sm).clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("Images", local::shortcuts::CUSTOM_COVER_EXTENSIONS)
                        .pick_file()
                {
                    g.custom_cover = Some(path.display().to_string());
                }
                if g.custom_cover.is_some()
                    && w::button(ui, t, None, t!("Clear"), w::Kind::Ghost, w::Size::Sm).clicked()
                {
                    g.custom_cover = None;
                }
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let ok = !g.exe.trim().trim_matches('"').trim().is_empty() && !g.name.trim().is_empty();
                let label = if editing { t!("Save") } else { t!("Add to library") };
                if ui.add_enabled_ui(ok, |ui| w::button(ui, t, (!editing).then_some(icons::PLUS), label, w::Kind::Primary, w::Size::Md)).inner.clicked() {
                    add = true;
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });
        if add {
            let game = self.adding.as_ref().unwrap().clone();
            match self.save_shortcut(game) {
                Ok(index) => {
                    if !editing {
                        ctx.toast(t!("{name} was added to your library", name = self.custom[index].name));
                    }
                    self.custom_selected = Some(index);
                    self.plugin_selected = None;
                    self.selected = None;
                    self.collections_view = None;
                    self.adding = None;
                    self.editing_shortcut = None;
                }
                Err(message) => ctx.toast(i18n::tr_dyn(message)),
            }
        } else if close || modal.should_close() {
            self.adding = None;
            self.editing_shortcut = None;
        } else if import {
            self.adding = None;
            self.begin_shortcut_import(ctx, ui.ctx().clone());
        }
    }

    /// Steam's non-Steam games for this account, each with whether it's
    /// new here (not in Aurora's list yet).
    fn begin_shortcut_import(&mut self, ctx: &mut Ctx, egui: egui::Context) {
        if !self.can_import_shortcuts(ctx) {
            ctx.toast(t!("Sign in to import your Steam shortcuts."));
            return;
        }
        self.importing = None;
        let owner = ctx.state.steam_id;
        let root = ctx.local.steam_root.clone();
        let id = owner as u32;
        if id == 0 || root.as_os_str().is_empty() {
            self.importing_rx = None;
            self.importing = Some((owner, Vec::new()));
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.importing_rx = Some((owner, rx));
        std::thread::spawn(move || {
            let list = Self::read_account_shortcuts(&root, id);
            let _ = tx.send(list);
            egui.request_repaint();
        });
    }

    fn can_import_shortcuts(&self, ctx: &Ctx) -> bool {
        let owner = ctx.state.steam_id;
        owner != 0 && (!client::STANDALONE_ARM || (self.account == Some(owner) && ctx.state.account != "demo"))
    }

    fn read_account_shortcuts(root: &std::path::Path, id: u32) -> Vec<local::shortcuts::Shortcut> {
        // Strictly scoped to this single account via `Some(id)` (no fallback to
        // other accounts, symlink-safe, and bounded by MAX_SHORTCUT_VDF_BYTES).
        if id == 0 || root.as_os_str().is_empty() {
            return Vec::new();
        }
        local::shortcuts::load(root, Some(id))
    }

    fn account_shortcuts(ctx: &Ctx) -> Vec<local::shortcuts::Shortcut> {
        Self::read_account_shortcuts(&ctx.local.steam_root, ctx.state.steam_id as u32)
    }

    /// The display cache must also change when same-sized custom rows are edited.
    /// Keep the current owner and exact match inputs; names/covers are unrelated
    /// to import identity. This method performs no disk reads.
    pub(crate) fn bp_shortcut_discovery_revision(&self, ctx: &Ctx) -> Option<u64> {
        if !self.can_import_shortcuts(ctx) || self.account != Some(ctx.state.steam_id) {
            return None;
        }
        Some(self.shortcut_discovery_revision_for_owner(ctx.state.steam_id))
    }

    fn shortcut_discovery_revision_for_owner(&self, owner: SteamId) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        owner.hash(&mut h);
        for c in self.custom.iter().filter(|c| self.shortcut_owned_by(c, Some(owner))) {
            (c.steam_app_id, &c.exe, &c.start_dir, &c.args).hash(&mut h);
        }
        h.finish()
    }

    pub(crate) fn bp_shortcut_discovery_matches(&self, ctx: &Ctx, revision: u64)
        -> Option<ShortcutDiscoveryMatches> {
        if self.bp_shortcut_discovery_revision(ctx) != Some(revision) {
            return None;
        }
        Some(ShortcutDiscoveryMatches { rows: self.custom.iter()
            .filter(|c| self.shortcut_belongs_to_active_account(c))
            .map(|c| (c.steam_app_id, c.exe.clone(), c.start_dir.clone(), c.args.clone()))
            .collect() })
    }

    pub(crate) fn steam_shortcuts(&self, ctx: &Ctx) -> Vec<(local::shortcuts::Shortcut, bool)> {
        if !self.can_import_shortcuts(ctx) {
            return Vec::new();
        }
        Self::account_shortcuts(ctx).into_iter().map(|s| {
            let new = !self.custom.iter().any(|c| self.shortcut_belongs_to_active_account(c) && c.already_imported(&s));
            (s, new)
        }).collect()
    }

    pub(crate) fn import_shortcuts(&mut self, picks: Vec<local::shortcuts::Shortcut>) -> usize {
        let owner = self.active_shortcut_owner();
        let before = self.custom.len();
        for s in picks {
            if s.exe.trim().is_empty() {
                continue;
            }
            if self.custom.iter().any(|c| self.shortcut_owned_by(c, owner) && c.already_imported(&s)) {
                continue;
            }
            let import_owner = owner.filter(|_| !s.hidden && !s.name.trim().is_empty() && s.app_id != 0);
            let entity = import_owner.map(|owner| new_collection_import_entity(owner, s.app_id));
            self.custom.push(CustomGame {
                name: s.display_name(),
                exe: s.exe,
                args: s.launch_options,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                plugin_wrappers: Default::default(),
                start_dir: s.start_dir,
                steam_app_id: (s.app_id != 0).then_some(s.app_id),
                prefix_owner: owner.filter(|_| client::STANDALONE_ARM && s.app_id != 0 && (s.hidden || s.name.trim().is_empty())),
                visible_import_owner: owner.filter(|_| !s.hidden && !s.name.trim().is_empty()),
                collection_import_owner: import_owner,
                owner_account_id: owner,
                custom_cover: (!s.icon.trim().is_empty()).then_some(s.icon),
                tags: Vec::new(),
                collections: Vec::new(),
                shortcut_entity: entity,
                property_instance: ShortcutPropertyInstance::default(),
                shortcut_revision: 0,
                shortcut_compat: None,
            });
        }
        self.custom.len() - before
    }

    /// Pick which of Steam's non-Steam games to bring in.
    fn import_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        if let Some((owner, rx)) = &self.importing_rx {
            if *owner != ctx.state.steam_id {
                self.importing_rx = None;
            } else {
                match rx.try_recv() {
                    Ok(list) => {
                        let owner = *owner;
                        self.importing_rx = None;
                        self.importing = Some((owner, list.into_iter().map(|s| (s, false)).collect()));
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.importing_rx = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        let mut close = false;
                        ui::widgets::modal(ui.ctx(), egui::Id::unique("import-shortcuts")).show(ui.ctx(), |ui| {
                            ui.set_width(520.0);
                            ui.label(w::text_bold(t!("Import from Steam"), 20.0, t.text));
                            ui.add_space(8.0);
                            ui.label(w::text(t!("Loading…"), 13.5, t.text_dim));
                            ui.add_space(10.0);
                            if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                                close = true;
                            }
                        });
                        if close || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            self.importing_rx = None;
                        }
                        return;
                    }
                }
            }
        }
        let active_owner = self.active_shortcut_owner();
        let Some((owner, list)) = &mut self.importing else { return };
        if *owner != ctx.state.steam_id {
            self.importing = None;
            return;
        }
        let custom = &self.custom;
        let available = |s: &local::shortcuts::Shortcut| {
            !custom.iter().any(|c| {
                let owned = match active_owner.filter(|&id| id != 0) {
                    Some(acct) => c.owner_account_id == Some(acct),
                    None => c.owner_account_id.is_none(),
                };
                owned && c.already_imported(s)
            })
        };
        let mut close = false;
        let mut go = false;
        ui::widgets::modal(ui.ctx(), egui::Id::unique("import-shortcuts")).show(ui.ctx(), |ui| {
            ui.set_width(520.0);
            ui.label(w::text_bold(t!("Import from Steam"), 20.0, t.text));
            ui.add(egui::Label::new(w::text(t!("Non-Steam games you added in the official Steam client. Ones already in Aurora are left out."), 12.5, t.text_dim)).wrap());
            ui.add_space(8.0);
            if list.is_empty() {
                ui.label(w::text(t!("Steam has no non-Steam games for this account."), 13.0, t.text_faint));
            } else if list.iter().any(|(s, _)| available(s)) {
                let mut all = list.iter().all(|(s, on)| *on || !available(s));
                if w::check(ui, t, &mut all, t!("Select all")).changed() {
                    for (s, tick) in list.iter_mut() {
                        *tick = all && available(s);
                    }
                }
            }
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                for (s, tick) in list.iter_mut() {
                    let new = available(s);
                    ui.add_enabled_ui(new, |ui| {
                        ui.horizontal(|ui| {
                            let mut on = *tick && new;
                            let label = if new { s.display_name() } else { t!("{name} (already added)", name = s.display_name()).to_string() };
                            if w::check(ui, t, &mut on, label).changed() {
                                *tick = on;
                            }
                            if s.hidden {
                                ui.label(w::text(t!("hidden in Steam"), 11.5, t.text_faint));
                            }
                        });
                        ui.add(egui::Label::new(w::text(&s.exe, 11.5, t.text_faint).monospace()).truncate());
                    });
                    ui.add_space(4.0);
                }
            });
            ui.add_space(10.0);
            let n = list.iter().filter(|(_, tick)| *tick).count();
            ui.horizontal(|ui| {
                if ui.add_enabled_ui(n > 0, |ui| w::button(ui, t, Some(icons::DOWNLOAD), &t!("Import {n}", n = n), w::Kind::Primary, w::Size::Md)).inner.clicked() {
                    go = true;
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });
        if go {
            let (_, picks) = self.importing.take().unwrap_or_default();
            let n = self.import_shortcuts(picks.into_iter().filter(|(_, tick)| *tick).map(|(s, _)| s).collect());
            ctx.toast(t!("Imported {n} non-Steam games from Steam", n = n));
        } else if close || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.importing = None;
        }
    }

    /// Steam-style "Your Collections" overview: "+ Create a new collection" plus a card for each collection.
    fn collections_overview(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let mut open_detail: Option<usize> = None;
        let mut rename_col: Option<(usize, String)> = None;
        let mut delete_col: Option<usize> = None;
        let mut create_new = false;
        let mut drop_add: Option<(usize, AppId)> = None;

        let mut order: Vec<usize> = (0..self.collections.len()).collect();
        order.sort_by(|&a, &b| self.collections[a].name.to_lowercase().cmp(&self.collections[b].name.to_lowercase()).then(a.cmp(&b)));
        let cards: Vec<Option<(usize, String, Vec<AppId>, usize)>> = std::iter::once(None)
            .chain(order.into_iter().map(|i| {
                let c = &self.collections[i];
                let preview: Vec<AppId> = c.games.iter().copied().take(4).collect();
                Some((i, c.name.clone(), preview, c.games.len()))
            }))
            .collect();

        egui::ScrollArea::vertical().id_salt("lib-collections-overview").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(24.0);
            w::centered(ui, 1400.0, 28.0, |ui| {
                ui.label(w::text_semibold(t!("Your collections").to_uppercase(), 14.0, t.text_dim));
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.device_groups(ctx.state).is_some() {
                    ui.add_space(12.0);
                    if w::button(ui, t, Some(icons::TAG), t!("Collections on this device"), w::Kind::Secondary, w::Size::Md).clicked() {
                        self.collections_view = Some(CollectionsView::Device(None));
                        self.dragging_game = None;
                        return;
                    }
                }
                ui.add_space(16.0);
                let (card_w, card_h, gap) = (196.0_f32, 236.0_f32, 18.0_f32);
                let avail = ui.available_width();
                let cols = (((avail + gap) / (card_w + gap)).floor() as usize).max(1);
                let radius = t.corner();
                for row in cards.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for card in row {
                            let (rect, resp) = ui.allocate_exact_size(vec2(card_w, card_h), Sense::click());
                            let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                            match card {
                                None => {
                                    ui.painter().rect_filled(rect, radius, w::mix(t.surface, t.surface_hover, hover));
                                    ui.painter().rect_stroke(rect, radius, Stroke::new(1.0, w::mix(t.border, t.accent, hover * 0.65)), egui::StrokeKind::Inside);
                                    ui.painter().text(
                                        pos2(rect.center().x, rect.center().y - 24.0),
                                        Align2::CENTER_CENTER,
                                        icons::PLUS,
                                        w::font(32.0),
                                        w::mix(t.text_dim, t.text, hover),
                                    );
                                    let mut create_job = egui::text::LayoutJob::simple(
                                        t!("Create a new collection").to_uppercase(),
                                        w::font_bold(12.5),
                                        w::mix(t.text_dim, t.text, hover),
                                        card_w - 28.0,
                                    );
                                    create_job.halign = Align::Center;
                                    let galley = ui.painter().layout_job(create_job);
                                    ui.painter().galley(
                                        pos2(rect.center().x, rect.center().y + 12.0),
                                        galley,
                                        w::mix(t.text_dim, t.text, hover),
                                    );
                                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                        create_new = true;
                                    }
                                }
                                Some((i, name, preview, count)) => {
                                    let (drop_hover, dropped) = self.check_drop_on_rect(ui, rect);
                                    if let Some(app_id) = dropped {
                                        drop_add = Some((*i, app_id));
                                    }
                                    paint_collection_collage(ui, t, rect, preview, radius);
                                    let scrim = if drop_hover {
                                        Color32::from_black_alpha(120)
                                    } else {
                                        Color32::from_black_alpha((165.0 - hover * 35.0) as u8)
                                    };
                                    ui.painter().rect_filled(rect, radius, scrim);
                                    let stroke = if drop_hover {
                                        Stroke::new(2.0, t.accent)
                                    } else {
                                        Stroke::new(1.0, w::mix(t.border, t.text_faint, hover))
                                    };
                                    ui.painter().rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);
                                    let mut job = egui::text::LayoutJob::simple(
                                        name.to_uppercase(),
                                        w::font_bold(15.0),
                                        Color32::WHITE,
                                        card_w - 24.0,
                                    );
                                    job.halign = Align::Center;
                                    job.wrap.max_rows = 3;
                                    let title_g = ui.painter().layout_job(job);
                                    let count_g = ui.painter().layout_no_wrap(format!("( {count} )"), w::font_medium(13.0), Color32::from_white_alpha(205));
                                    let total_h = title_g.size().y + 6.0 + count_g.size().y;
                                    let top_y = rect.center().y - total_h * 0.5;
                                    ui.painter().galley(pos2(rect.center().x, top_y), title_g, Color32::WHITE);
                                    ui.painter().galley(pos2(rect.center().x - count_g.size().x * 0.5, top_y + total_h - count_g.size().y), count_g, Color32::from_white_alpha(205));
                                    resp.context_menu(|ui| {
                                        if ui.button(format!("{}   {}", icons::NOTE, t!("Rename"))).clicked() {
                                            rename_col = Some((*i, name.clone()));
                                            ui.close();
                                        }
                                        if ui.button(format!("{}   {}", icons::TRASH, t!("Delete collection"))).clicked() {
                                            delete_col = Some(*i);
                                            ui.close();
                                        }
                                    });
                                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                        open_detail = Some(*i);
                                    }
                                }
                            }
                        }
                    });
                    ui.add_space(gap);
                }
            });
            ui.add_space(28.0);
        });

        if let Some((col_idx, app_id)) = drop_add {
            self.add_game_to_collection(col_idx, app_id, ctx);
        }
        if create_new {
            self.naming = Some((None, String::new(), None));
        } else if let Some((i, name)) = rename_col {
            self.naming = Some((Some(i), name, None));
        } else if let Some(i) = delete_col {
            self.delete_collection(i);
        } else if let Some(i) = open_detail {
            self.collections_view = Some(CollectionsView::Detail(i));
        }
    }

    /// Steam-style single collection view with rename/delete and drag-and-drop from the sidebar.
    fn collection_detail(&mut self, i: usize, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some((name, game_ids)) = self.collections.get(i).map(|c| (c.name.clone(), c.games.clone())) else {
            self.collections_view = Some(CollectionsView::Overview);
            return;
        };
        let mut back = false;
        let mut rename = false;
        let mut delete_this = false;
        let mut open_game: Option<AppId> = None;
        let mut remove_game: Option<AppId> = None;
        let mut dropped_game: Option<AppId> = None;

        let history = ListHistory::new(ctx.state, &ctx.local.accounts, matches!(self.sort, Sort::Recent | Sort::Playtime));
        let mut items: Vec<Entry> = entries(ctx.state, ctx.local)
            .into_iter()
            .filter(|e| game_ids.contains(&e.app_id))
            .collect();
        history.sort(&mut items, self.sort);

        let viewport_bottom = ui.max_rect().bottom();
        egui::ScrollArea::vertical().id_salt(("lib-collection-detail", i)).auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(24.0);
            w::centered(ui, 1400.0, 28.0, |ui| {
                ui.horizontal(|ui| {
                    if w::button(ui, t, Some(icons::BACK), t!("Collections"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        back = true;
                    }
                    ui.add_space(6.0);
                    ui.label(w::text_bold(&name, 22.0, t.text));
                    if w::icon_button(ui, t, icons::NOTE, t!("Rename collection"), false, 0).clicked() {
                        rename = true;
                    }
                    ui.label(w::text(format!("({})", items.len()), 15.0, t.text_faint));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::button(ui, t, Some(icons::TRASH), t!("Delete collection"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            delete_this = true;
                        }
                    });
                });
                ui.add_space(6.0);
                let (line_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                ui.painter().hline(line_rect.x_range(), line_rect.center().y, Stroke::new(1.0, t.border));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label(w::text(t!("Sort"), 13.0, t.text_faint));
                    w::segmented(ui, t, &mut self.sort, &[(Sort::Name, t!("Name")), (Sort::Recent, t!("Recent")), (Sort::Playtime, t!("Hours")), (Sort::Size, t!("Size"))]);
                    ui.add_space(10.0);
                    ui.label(w::text(icons::GRID, 15.0, t.text_faint));
                    ui.add(egui::Slider::new(&mut self.tile, 110.0..=220.0).show_value(false)).on_hover_text(t!("Tile size"));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.dragging_game.is_some() {
                            ui.label(w::text_medium(t!("Drop here to add to {name}", name = name.clone()), 13.0, t.accent));
                        } else if !items.is_empty() {
                            ui.label(w::text(t!("Drag games from the sidebar to add"), 12.5, t.text_faint));
                        }
                    });
                });
                ui.add_space(14.0);

                let drop_top = ui.cursor().top();
                let avail_w = ui.available_width();
                let min_drop_h = (viewport_bottom - drop_top - 28.0).max(320.0);
                let drop_rect = Rect::from_min_size(pos2(ui.cursor().left(), drop_top), vec2(avail_w, min_drop_h));

                if items.is_empty() {
                    let (rect, _) = ui.allocate_exact_size(vec2(avail_w, min_drop_h), Sense::hover());
                    let (drop_hover, dropped) = self.check_drop_on_rect(ui, rect);
                    if let Some(app_id) = dropped {
                        dropped_game = Some(app_id);
                    }
                    if self.dragging_game.is_some() {
                        let fill = if drop_hover { t.accent.gamma_multiply(0.1) } else { t.accent.gamma_multiply(0.03) };
                        let stroke = if drop_hover { Stroke::new(2.0, t.accent) } else { Stroke::new(1.0, t.accent.gamma_multiply(0.45)) };
                        ui.painter().rect_filled(rect, t.corner(), fill);
                        ui.painter().rect_stroke(rect, t.corner(), stroke, egui::StrokeKind::Inside);
                    }
                    let msg_color = if drop_hover { t.accent } else { t.text_dim };
                    ui.painter().text(
                        pos2(rect.center().x, rect.top() + (rect.height() * 0.28).max(72.0)),
                        Align2::CENTER_CENTER,
                        t!("Drag games here to build this collection."),
                        w::font(15.0),
                        msg_color,
                    );
                } else {
                    let gap = 14.0;
                    let cols = (((avail_w + gap) / (self.tile + gap)).floor() as usize).max(1);
                    let w_tile = ((avail_w - gap * (cols - 1) as f32) / cols as f32).floor();
                    let size = vec2(w_tile, (w_tile * 1.5).round());
                    for row in items.chunks(cols) {
                        if w::skip_offscreen_row(ui, size.y) {
                            ui.add_space(gap);
                            continue;
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for e in row {
                                let r = w::game_tile(ui, t, &art::capsule(e.app_id), &art::header(e.app_id), e.name, e.installed.is_some(), size);
                                let x_rect = Rect::from_min_size(pos2(r.rect.right() - 28.0, r.rect.top() + 6.0), vec2(22.0, 22.0));
                                let pointer_in_x = ui.ctx().pointer_latest_pos().is_some_and(|p| x_rect.contains(p));
                                let show_x = self.dragging_game.is_none() && (r.hovered() || pointer_in_x);
                                let mut removed_here = false;
                                if show_x {
                                    let x_resp = ui.interact(x_rect, ui.scope_id().with(("col-rm", i, e.app_id)), Sense::click());
                                    let bg = if x_resp.hovered() { t.danger } else { Color32::from_black_alpha(180) };
                                    ui.painter().rect_filled(x_rect, CornerRadius::same(4), bg);
                                    ui.painter().text(x_rect.center(), Align2::CENTER_CENTER, icons::X, w::font(12.0), Color32::WHITE);
                                    if x_resp.on_hover_text(t!("Remove from collection")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                        remove_game = Some(e.app_id);
                                        removed_here = true;
                                    }
                                }
                                self.game_menu(t, ctx, &r, e.app_id, e.installed.is_some(), ctx.state.playing == Some(e.app_id));
                                if !removed_here && !pointer_in_x && r.clicked() {
                                    open_game = Some(e.app_id);
                                }
                            }
                        });
                        ui.add_space(gap);
                    }
                    let used_bottom = ui.cursor().top();
                    if used_bottom < drop_rect.bottom() {
                        ui.allocate_exact_size(vec2(avail_w, drop_rect.bottom() - used_bottom), Sense::hover());
                    }
                    let full_drop_rect = Rect::from_min_max(drop_rect.min, pos2(drop_rect.right(), used_bottom.max(drop_rect.bottom())));
                    let (drop_hover, dropped) = self.check_drop_on_rect(ui, full_drop_rect);
                    if let Some(app_id) = dropped {
                        dropped_game = Some(app_id);
                    }
                    if self.dragging_game.is_some() {
                        let pad_rect = full_drop_rect.expand(6.0);
                        let fill = if drop_hover { t.accent.gamma_multiply(0.08) } else { Color32::TRANSPARENT };
                        let stroke = if drop_hover { Stroke::new(2.0, t.accent) } else { Stroke::new(1.0, t.accent.gamma_multiply(0.4)) };
                        ui.painter().rect_filled(pad_rect, t.corner(), fill);
                        ui.painter().rect_stroke(pad_rect, t.corner(), stroke, egui::StrokeKind::Inside);
                    }
                }
            });
            ui.add_space(28.0);
        });
        drop(items);

        if let Some(app_id) = dropped_game {
            self.add_game_to_collection(i, app_id, ctx);
        }
        if let Some(app_id) = remove_game {
            if let Some(c) = self.collections.get_mut(i) && c.games.remove(&app_id) {
                self.bump_collections_rev();
            }
        }
        if back {
            self.collections_view = Some(CollectionsView::Overview);
        } else if rename {
            self.naming = Some((Some(i), name, None));
        } else if delete_this {
            self.delete_collection(i);
        } else if let Some(id) = open_game {
            self.selected = Some(id);
            self.custom_selected = None;
            self.plugin_selected = None;
            self.collections_view = None;
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn retire_account_prompts(&mut self) {
        // Deferred actions and uninstall use the selected game when the next frame runs.
        self.pending = None;
        self.dialog = None;
        self.menu_request = None;
        self.install_dialog = None;
        self.storage_dialog = None;
        self.props = None;
        self.preferred_copy = None;
        self.pending_preferred_copy = None;
        self.cancel_shortcut_dialogs();
        self.custom_selected = None;
        self.plugin_selected = None;
        self.selected = None;
    }

    fn cancel_shortcut_dialogs(&mut self) {
        self.prefix_choice = None;
        self.adding = None;
        self.editing_shortcut = None;
        self.importing = None;
        self.importing_rx = None;
    }

    fn active_shortcut_owner(&self) -> Option<SteamId> {
        self.account.filter(|&id| id != 0)
    }

    fn shortcut_owned_by(&self, game: &CustomGame, owner: Option<SteamId>) -> bool {
        match owner.filter(|&id| id != 0) {
            Some(acct) => game.owner_account_id == Some(acct),
            None => game.owner_account_id.is_none(),
        }
    }

    fn shortcut_belongs_to_active_account(&self, game: &CustomGame) -> bool {
        self.shortcut_owned_by(game, self.active_shortcut_owner())
    }

    /// Migrate legacy unscoped `CustomGame` entries (`owner_account_id == None`)
    /// to their recorded import owner or the first signed-in non-demo account.
    /// Persisted strictly in Aurora's own store (never writes `shortcuts.vdf`).
    fn migrate_legacy_shortcuts(&mut self, steam_id: SteamId) {
        if steam_id == 0 {
            return;
        }
        for game in &mut self.custom {
            if game.owner_account_id.is_none() {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !game.plugin_wrappers.empty() { self.wrappers_dirty.store(true, std::sync::atomic::Ordering::Relaxed); }
                game.owner_account_id = game
                    .visible_import_owner
                    .or(game.prefix_owner)
                    .filter(|&id| id != 0)
                    .or(Some(steam_id));
            }
        }
    }

    fn matching_shortcuts(&self) -> Vec<usize> {
        let visible = self.custom.iter().enumerate().filter(|(_, g)| self.shortcut_belongs_to_active_account(g));
        if self.search.trim().is_empty() { return visible.map(|(i, _)| i).collect(); }
        let labels: Vec<_> = visible.map(|(i, g)| {
            let label = g.steam_app_id.filter(|&id| id != 0)
                .map(|id| format!("ID {id} · {}", g.name)).unwrap_or_default();
            (i, g.name.as_str(), label)
        }).collect();
        crate::bigpicture::search_rank::ranked_shortcut_indices(&self.search,
            labels.iter().map(|(i, name, label)| (*i, *name, label.as_str())))
    }

    fn plugin_shortcuts_config_root(&self) -> Option<PathBuf> {
        if let Some(root) = &self.plugin_shortcuts.config_root_override {
            return Some(root.clone());
        }
        #[cfg(not(test))]
        {
            Some(client::store::config_dir())
        }
        #[cfg(test)]
        {
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn set_plugin_shortcuts_config_root(&mut self, root: PathBuf) {
        self.plugin_shortcuts.config_root_override = Some(root);
        self.plugin_shortcuts.stamp = None;
        self.plugin_shortcuts.last_checked = None;
        self.plugin_shortcuts.last_loaded = None;
        self.plugin_shortcuts.vdf_stamp = None;
        self.plugin_shortcuts.vdf_last_checked = None;
    }

    fn clear_plugin_shortcuts(&mut self) {
        self.plugin_shortcuts.owner = None;
        self.plugin_shortcuts.stamp = None;
        self.plugin_shortcuts.last_checked = None;
        self.plugin_shortcuts.last_loaded = None;
        self.plugin_shortcuts.entries.clear();
        self.plugin_shortcuts.vdf_owner = None;
        self.plugin_shortcuts.vdf_steam_root = None;
        self.plugin_shortcuts.vdf_stamp = None;
        self.plugin_shortcuts.vdf_last_checked = None;
        self.plugin_shortcuts.vdf_app_ids.clear();
        self.plugin_selected = None;
    }

    /// Replace the live in-memory projection of plugin shortcuts for `owner`.
    /// Strictly read-only with respect to Steam's `shortcuts.vdf` and Aurora's
    /// persisted `Saved::custom` store: removals in the snapshot disappear live.
    pub(crate) fn apply_plugin_shortcuts_snapshot(
        &mut self,
        owner: SteamId,
        snapshot: Vec<(local::shortcuts::Shortcut, local::shortcuts::ShortcutOrigin)>,
    ) {
        if owner == 0 {
            self.clear_plugin_shortcuts();
            return;
        }
        let filtered = local::shortcuts::filter_plugin_shortcuts_against_vdf(&[], snapshot);
        let mut seen_ids = HashSet::with_capacity(filtered.len());
        let mut entries = Vec::with_capacity(filtered.len());
        for (shortcut, origin) in filtered {
            seen_ids.insert(shortcut.app_id);
            entries.push(PluginShortcutEntry { owner, shortcut, origin });
        }
        self.plugin_shortcuts.owner = Some(owner);
        self.plugin_shortcuts.entries = entries;
        self.plugin_shortcuts
            .custom_covers
            .retain(|&(entry_owner, app_id), _| entry_owner != owner || seen_ids.contains(&app_id));
        if let Some(selected) = self.plugin_selected
            && !self
                .visible_plugin_shortcuts_for(self.active_shortcut_owner())
                .any(|entry| entry.key() == selected)
        {
            self.plugin_selected = None;
        }
    }

    fn sync_plugin_shortcuts_live(&mut self, owner: SteamId, force: bool) {
        if owner == 0 {
            self.clear_plugin_shortcuts();
            return;
        }
        let Some(root) = self.plugin_shortcuts_config_root() else {
            if self.plugin_shortcuts.owner != Some(owner) {
                self.clear_plugin_shortcuts();
            }
            return;
        };
        let owner_changed = self.plugin_shortcuts.owner != Some(owner);
        let now = std::time::Instant::now();
        if !force
            && !owner_changed
            && self
                .plugin_shortcuts
                .last_checked
                .is_some_and(|at| now.duration_since(at) < PLUGIN_SHORTCUT_POLL_INTERVAL)
        {
            return;
        }
        let stamp = PluginShortcutFileStamp::probe(&root, owner);
        self.plugin_shortcuts.last_checked = Some(now);
        let revalidate = stamp.exists
            && self
                .plugin_shortcuts
                .last_loaded
                .is_none_or(|at| now.duration_since(at) >= PLUGIN_SHORTCUT_REVALIDATE_INTERVAL);
        if !force && !owner_changed && self.plugin_shortcuts.stamp.as_ref() == Some(&stamp) && !revalidate {
            return;
        }
        let dirs = directories::BaseDirs::new();
        let loaded = match local::shortcuts::try_load_plugin_shortcuts(
            &root,
            owner,
            dirs.as_ref().map(|d| d.home_dir()),
        ) {
            Ok(rows) => rows,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::Unsupported {
                    tracing::warn!(
                        kind = ?err.kind(),
                        "Plugin shortcuts store malformed or unreadable; failing closed without affecting user shortcuts"
                    );
                }
                Vec::new()
            }
        };
        self.apply_plugin_shortcuts_snapshot(owner, loaded);
        self.plugin_shortcuts.stamp = Some(stamp);
        self.plugin_shortcuts.last_loaded = Some(now);
    }

    fn sync_vdf_shortcut_context(&mut self, owner: SteamId, steam_root: &std::path::Path, force: bool) {
        let account_id = owner as u32;
        if owner == 0 || account_id == 0 || steam_root.as_os_str().is_empty() {
            self.plugin_shortcuts.vdf_owner = None;
            self.plugin_shortcuts.vdf_steam_root = None;
            self.plugin_shortcuts.vdf_stamp = None;
            self.plugin_shortcuts.vdf_last_checked = None;
            self.plugin_shortcuts.vdf_app_ids.clear();
            return;
        }
        let context_changed = self.plugin_shortcuts.vdf_owner != Some(owner)
            || self.plugin_shortcuts.vdf_steam_root.as_deref() != Some(steam_root);
        let now = std::time::Instant::now();
        if !force
            && !context_changed
            && self
                .plugin_shortcuts
                .vdf_last_checked
                .is_some_and(|at| now.duration_since(at) < PLUGIN_SHORTCUT_POLL_INTERVAL)
        {
            return;
        }
        let stamp = PluginShortcutFileStamp::probe_vdf(steam_root, account_id);
        self.plugin_shortcuts.vdf_last_checked = Some(now);
        if !force && !context_changed && self.plugin_shortcuts.vdf_stamp.as_ref() == Some(&stamp) {
            return;
        }
        let ids: HashSet<u32> = if stamp.exists {
            Self::read_account_shortcuts(steam_root, account_id)
                .into_iter()
                .filter_map(|s| (s.app_id != 0).then_some(s.app_id))
                .collect()
        } else {
            HashSet::new()
        };
        self.plugin_shortcuts.vdf_owner = Some(owner);
        self.plugin_shortcuts.vdf_steam_root = Some(steam_root.to_path_buf());
        self.plugin_shortcuts.vdf_stamp = Some(stamp);
        self.plugin_shortcuts.vdf_app_ids = ids;
        if let Some(selected) = self.plugin_selected
            && !self
                .visible_plugin_shortcuts_for(self.active_shortcut_owner())
                .any(|entry| entry.key() == selected)
        {
            self.plugin_selected = None;
        }
    }

    fn sync_plugin_shortcuts_for_ctx(&mut self, ctx: &Ctx, force: bool) {
        if ctx.state.account == "demo" {
            self.clear_plugin_shortcuts();
            return;
        }
        if ctx.state.steam_id != 0 && self.account.is_some_and(|a| a != ctx.state.steam_id) {
            return;
        }
        let owner = if ctx.state.steam_id != 0 {
            ctx.state.steam_id
        } else {
            self.active_shortcut_owner().unwrap_or(0)
        };
        if owner == 0 {
            self.clear_plugin_shortcuts();
            return;
        }
        self.sync_plugin_shortcuts_live(owner, force);
        self.sync_vdf_shortcut_context(owner, &ctx.local.steam_root, force);
    }

    fn visible_plugin_shortcuts_for(&self, owner: Option<SteamId>) -> impl Iterator<Item = &PluginShortcutEntry> + '_ {
        let active_owner = owner.filter(|&id| id != 0);
        let matches_owner = active_owner.is_some() && self.plugin_shortcuts.owner == active_owner;
        let check_vdf_ids = active_owner.is_some() && self.plugin_shortcuts.vdf_owner == active_owner;
        self.plugin_shortcuts.entries.iter().filter(move |entry| {
            if !matches_owner || Some(entry.owner) != active_owner {
                return false;
            }
            // Steam's `shortcuts.vdf` (even prior to import) and user-created
            // Aurora shortcuts always take deterministic precedence over a
            // plugin shortcut sharing an app ID or target.
            if check_vdf_ids && self.plugin_shortcuts.vdf_app_ids.contains(&entry.shortcut.app_id) {
                return false;
            }
            !self.custom.iter().any(|c| {
                self.shortcut_owned_by(c, active_owner)
                    && (c.steam_app_id == Some(entry.shortcut.app_id) || c.already_imported(&entry.shortcut))
            })
        })
    }

    fn matching_plugin_shortcuts(&self) -> Vec<(egui::Id, String)> {
        let visible: Vec<_> = self
            .visible_plugin_shortcuts_for(self.active_shortcut_owner())
            .map(|entry| (entry.key(), entry.display_name(), entry.shortcut.app_id))
            .collect();
        if self.search.trim().is_empty() {
            return visible.into_iter().map(|(key, name, _)| (key, name)).collect();
        }
        let labels: Vec<_> = visible
            .iter()
            .enumerate()
            .map(|(i, (_, name, id))| (i, name.as_str(), format!("ID {id} · {name}")))
            .collect();
        let order = crate::bigpicture::search_rank::ranked_shortcut_indices(
            &self.search,
            labels.iter().map(|(i, name, label)| (*i, *name, label.as_str())),
        );
        order
            .into_iter()
            .map(|i| (visible[i].0, visible[i].1.clone()))
            .collect()
    }

    fn plugin_shortcut_cover_url(&self, entry: &PluginShortcutEntry) -> Option<String> {
        if let Some(override_path) = self.plugin_property_record(entry).and_then(|record| record.values.cover.as_ref()) {
            return local::shortcuts::resolve_cover_url(override_path.as_deref());
        }
        let from_icon = local::shortcuts::resolve_cover_url(
            (!entry.shortcut.icon.trim().is_empty()).then_some(entry.shortcut.icon.as_str()),
        );
        let from_grid = from_icon.or_else(|| {
            let root = self
                .plugin_shortcuts
                .vdf_steam_root
                .as_deref()
                .filter(|_| self.plugin_shortcuts.vdf_owner == Some(entry.owner))?;
            local::shortcuts::resolve_grid_cover_url(root, entry.owner as u32, entry.shortcut.app_id)
        });
        // No unscoped numeric app-ID custom-art fallback.
        from_grid
    }

    fn effective_plugin_launch_options(&self, entry: &PluginShortcutEntry) -> String {
        // An empty publisher value is an empty value, not another account's
        // store-game options. No numeric-ID preference is authoritative here.
        entry.shortcut.launch_options.clone()
    }

    // The original saved shortcut normalization also accepted balanced single
    // quotes. Preserve that historical projection when handing raw metadata to
    // the existing double-quote-aware launch parser; never mutate its identity.
    fn shortcut_property_launch_path(value: &str) -> &str {
        let trimmed = value.trim();
        trimmed.strip_prefix('\'').and_then(|inner| inner.strip_suffix('\'')).unwrap_or(value)
    }

    fn resolve_custom_shortcut_launch(&self, game: &CustomGame) -> ResolvedShortcutLaunch {
        let steam_app_id = game.steam_app_id.filter(|&id| id != 0);
        ResolvedShortcutLaunch {
            key: game.key(),
            exe: Self::shortcut_property_launch_path(&game.exe).to_owned(),
            launch_options: game.args.clone(),
            start_dir: Self::shortcut_property_launch_path(&game.start_dir).to_owned(),
            steam_app_id,
            compat_tool: game.shortcut_compat.clone(),
            is_plugin: false,
            source_plugin: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            plugin_wrappers: game.plugin_wrappers,
        }
    }

    fn resolve_plugin_shortcut_launch(&self, entry: &PluginShortcutEntry) -> ResolvedShortcutLaunch {
        let app_id = entry.shortcut.app_id;
        ResolvedShortcutLaunch {
            key: entry.key(),
            exe: entry.shortcut.exe.clone(),
            launch_options: self.effective_plugin_launch_options(entry),
            start_dir: entry.shortcut.start_dir.clone(),
            steam_app_id: Some(app_id),
            compat_tool: self.plugin_property_record(entry).and_then(|record| record.values.pin.clone()),
            is_plugin: true,
            source_plugin: entry.source_plugin().map(str::to_owned),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            plugin_wrappers: PluginWrapperChoices::default(),
        }
    }

    fn plugin_property_identity(entry: &PluginShortcutEntry) -> (String, String) {
        let source = match &entry.origin {
            local::shortcuts::ShortcutOrigin::Plugin { source_plugin, desktop_entry } =>
                (source_plugin.as_str(), desktop_entry.as_str()),
            _ => ("", ""),
        };
        let entity = shortcut_property_digest(&("plugin", entry.owner, entry.shortcut.app_id, source));
        let fingerprint = shortcut_property_digest(&(&entity, &entry.shortcut.name, &entry.shortcut.exe,
            &entry.shortcut.start_dir, &entry.shortcut.launch_options, &entry.shortcut.icon));
        (entity, fingerprint)
    }

    fn plugin_property_record(&self, entry: &PluginShortcutEntry) -> Option<&ShortcutPropertyRecord> {
        let (entity, fingerprint) = Self::plugin_property_identity(entry);
        self.shortcut_property_book.records.get(&entity).filter(|record|
            record.plugin && record.owner == entry.owner && record.anchors.len() == 1 && record.anchors.first() == Some(&fingerprint))
    }

    fn restore_shortcut_properties(&mut self) {
        for game in &mut self.custom {
            let Some(owner) = game.owner_account_id.filter(|owner| *owner != 0) else { continue };
            let draft = game.property_draft(owner);
            let Some(record) = self.shortcut_property_book.records.get(&draft.entity) else { continue };
            if record.plugin || record.owner != owner || record.revision <= draft.revision
                || !record.anchors.contains(&draft.fingerprint) { continue; }
            game.apply_properties(draft.entity, record.revision, record.values.clone());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !game.plugin_wrappers.empty() {
                self.wrappers_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn shortcut_property_draft(&self, owner: SteamId, key: egui::Id) -> Option<ShortcutPropertyDraft> {
        if owner == 0 || self.active_shortcut_owner() != Some(owner)
            || self.running_shortcuts.lock().ok()?.entries.contains_key(&key) { return None; }
        let mut rows = self.custom.iter().filter(|game| game.owner_account_id == Some(owner) && game.key() == key);
        let local = rows.next();
        if rows.next().is_some() { return None; }
        let mut plugins = self.visible_plugin_shortcuts_for(Some(owner)).filter(|entry| entry.key() == key);
        let plugin = plugins.next();
        if plugins.next().is_some() || (local.is_some() && plugin.is_some()) { return None; }
        if let Some(game) = local { return Some(game.property_draft(owner)); }
        let entry = plugin?;
        let (entity, fingerprint) = Self::plugin_property_identity(entry);
        let record = self.plugin_property_record(entry);
        Some(ShortcutPropertyDraft {
            owner, key, plugin: true, entity, fingerprint,
            revision: record.map_or(0, |record| record.revision),
            instance: None, // Managed publisher fields remain read-only.
            values: ShortcutPropertyValues {
                name: entry.display_name(), exe: entry.shortcut.exe.clone(),
                start_dir: entry.shortcut.start_dir.clone(), args: entry.shortcut.launch_options.clone(),
                pin: record.and_then(|record| record.values.pin.clone()),
                cover: record.and_then(|record| record.values.cover.clone()),
            },
        })
    }

    /// Compare full owner/source/revision and old key. Publish only following
    /// atomic storage and exact readback, so errors never re-anchor the UI.
    pub(crate) fn commit_shortcut_properties(&mut self, expected: &ShortcutPropertyDraft,
        values: ShortcutPropertyValues) -> Result<egui::Id, &'static str> {
        let catalog = (values.pin != expected.values.pin).then(active_non_steam_runtime_catalog);
        self.commit_shortcut_properties_in_catalog(expected, values, catalog.as_deref())
    }

    pub(crate) fn commit_shortcut_properties_in_catalog(
        &mut self,
        expected: &ShortcutPropertyDraft,
        values: ShortcutPropertyValues,
        active_catalog: Option<&[(Option<String>, String)]>,
    ) -> Result<egui::Id, &'static str> {
        self.commit_shortcut_properties_with_catalog(expected, values, active_catalog, |before, after| {
            #[cfg(not(test))]
            before.commit(&client::store::config_dir(), after).map_err(|_| "Could not save shortcut properties.")?;
            #[cfg(test)]
            let _ = (before, after);
            Ok(())
        })
    }

    #[cfg(test)]
    fn commit_shortcut_properties_with(&mut self, expected: &ShortcutPropertyDraft,
        values: ShortcutPropertyValues,
        persist: impl FnOnce(&ShortcutPropertyBook, &ShortcutPropertyBook) -> Result<(), &'static str>,
    ) -> Result<egui::Id, &'static str> {
        let catalog = (values.pin != expected.values.pin).then(active_non_steam_runtime_catalog);
        self.commit_shortcut_properties_with_catalog(expected, values, catalog.as_deref(), persist)
    }

    fn commit_shortcut_properties_with_catalog(&mut self, expected: &ShortcutPropertyDraft,
        mut values: ShortcutPropertyValues,
        active_catalog: Option<&[(Option<String>, String)]>,
        persist: impl FnOnce(&ShortcutPropertyBook, &ShortcutPropertyBook) -> Result<(), &'static str>,
    ) -> Result<egui::Id, &'static str> {
        if self.shortcut_property_draft(expected.owner, expected.key).as_ref() != Some(expected) {
            return Err(t!("No matching games"));
        }
        if expected.plugin {
            if values.name != expected.values.name || values.exe != expected.values.exe
                || values.start_dir != expected.values.start_dir || values.args != expected.values.args {
                return Err(t!("No matching games"));
            }
        } else {
            // Persist the explicitly reviewed literal metadata, never the
            // normalized execution/import projection. An unchanged field's
            // quoting and whitespace must survive a different field's Save.
            if [&values.name, &values.exe, &values.start_dir, &values.args].into_iter()
                .zip([&expected.values.name, &expected.values.exe, &expected.values.start_dir, &expected.values.args])
                .any(|(value, old)| value != old && value.chars().count() > 4096) {
                return Err(t!("Character limit"));
            }
            // Validate through the very same historical single-quote adapter
            // that the resolved shortcut uses; the existing parser handles
            // double quotes, empty and malformed paths and launch options.
            if values.name.trim().is_empty() || values.exe.trim().is_empty()
                || client::LaunchArgs::validate_shortcut_properties(
                    Self::shortcut_property_launch_path(&values.exe),
                    Self::shortcut_property_launch_path(&values.start_dir), &values.args).is_err() {
                return Err(t!("Choose a program and enter a name."));
            }
        }
        // Only verify pin shape and exact active-catalog membership when the
        // compatibility pin is actually changing. An existing unavailable stored
        // pin must survive unrelated text or cover edits untouched.
        if values.pin != expected.values.pin {
            if values.pin.as_ref().is_some_and(|pin| !valid_shortcut_pin_shape(pin)) {
                return Err(t!("No matching games"));
            }
            let Some(catalog) = active_catalog else {
                return Err(t!("No matching games"));
            };
            if !catalog.iter().any(|(pin, _)| pin == &values.pin) {
                return Err(t!("No matching games"));
            }
        }
        if values.cover != expected.values.cover {
            if let Some(Some(raw)) = &values.cover {
                values.cover = Some(local::shortcuts::validate_cover_path(raw)?.map(|p| p.to_string_lossy().into_owned()));
            }
        }
        if values == expected.values { return Ok(expected.key); }
        let revision = expected.revision.checked_add(1).ok_or(t!("No matching games"))?;
        let mut next_book = self.shortcut_property_book.clone();
        let mut anchors = if expected.plugin { Vec::new() } else {
            next_book.records.get(&expected.entity).filter(|record| !record.plugin && record.owner == expected.owner)
                .map(|record| record.anchors.clone()).unwrap_or_default()
        };
        if !anchors.contains(&expected.fingerprint) { anchors.push(expected.fingerprint.clone()); }
        if anchors.len() > 128 { return Err(t!("No matching games")); }
        let mut local_update = None;
        let next_key = if expected.plugin { expected.key } else {
            let index = self.custom.iter().position(|game| game.owner_account_id == Some(expected.owner)
                && game.key() == expected.key).ok_or(t!("No matching games"))?;
            let mut next = self.custom[index].clone();
            next.apply_properties(expected.entity.clone(), revision, values.clone());
            let key = next.key();
            // Raw metadata changed, but preserve the previous normalized
            // duplicate check on an isolated comparison copy. Never publish
            // or execute that copy, and never compare across account owners.
            let mut canonical = next.clone();
            canonical.normalize();
            let canonical_key = canonical.key();
            if self.custom.iter().enumerate().any(|(other, game)| {
                if other == index || game.owner_account_id != Some(expected.owner) { return false; }
                if game.key() == key { return true; }
                let mut candidate = game.clone();
                candidate.normalize();
                candidate.key() == canonical_key
            }) {
                return Err(t!("Already imported"));
            }
            local_update = Some((index, next));
            key
        };
        next_book.records.insert(expected.entity.clone(), ShortcutPropertyRecord {
            owner: expected.owner, plugin: expected.plugin, revision, anchors, values,
        });
        persist(&self.shortcut_property_book, &next_book)?;
        self.shortcut_property_book = next_book;
        if let Some((index, next)) = local_update {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !next.plugin_wrappers.empty() {
                self.wrappers_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            self.custom[index] = next;
        }
        Ok(next_key)
    }

    pub(crate) fn resolve_shortcut_launch_by_key(&self, key: egui::Id) -> Option<ResolvedShortcutLaunch> {
        if let Some(game) = self
            .custom
            .iter()
            .find(|g| self.shortcut_belongs_to_active_account(g) && g.key() == key)
        {
            return Some(self.resolve_custom_shortcut_launch(game));
        }
        self.visible_plugin_shortcuts_for(self.active_shortcut_owner())
            .find(|entry| entry.key() == key)
            .map(|entry| self.resolve_plugin_shortcut_launch(entry))
    }

    pub(crate) fn resolve_shortcut_launch_by_app_id(&self, app_id: AppId) -> Option<ResolvedShortcutLaunch> {
        if app_id == 0 {
            return None;
        }
        if let Some(game) = self
            .custom
            .iter()
            .find(|g| self.shortcut_belongs_to_active_account(g) && g.steam_app_id == Some(app_id))
        {
            return Some(self.resolve_custom_shortcut_launch(game));
        }
        self.visible_plugin_shortcuts_for(self.active_shortcut_owner())
            .find(|entry| entry.shortcut.app_id == app_id)
            .map(|entry| self.resolve_plugin_shortcut_launch(entry))
    }

    pub(crate) fn add_bp_program(&mut self, owner: SteamId, path: &std::path::Path) -> Result<egui::Id, &'static str> {
        if owner == 0 || self.active_shortcut_owner() != Some(owner) || self.editing_shortcut.is_some() {
            return Err(t!("No matching games"));
        }
        let name = path.file_stem().and_then(|v| v.to_str()).unwrap_or_default().to_owned();
        let exe = path.to_str().ok_or(t!("Choose a program and enter a name."))?.to_owned();
        let index = self.save_shortcut(CustomGame { name, exe, ..Default::default() })?;
        Ok(self.custom[index].key())
    }

    fn save_shortcut(&mut self, mut game: CustomGame) -> Result<usize, &'static str> {
        game.normalize();
        if game.exe.trim().is_empty() || game.name.is_empty() {
            return Err(t!("Choose a program and enter a name."));
        }
        if let Some(raw_cover) = game.custom_cover.as_deref() {
            let validated = local::shortcuts::validate_cover_path(raw_cover)?;
            game.custom_cover = validated.map(|p| p.to_string_lossy().into_owned());
        }
        let owner = self.active_shortcut_owner();
        game.owner_account_id = owner;
        let target = self.editing_shortcut.map(|(i, _)| i);
        if self.custom.iter().enumerate().any(|(i, g)| {
            Some(i) != target && self.shortcut_owned_by(g, owner) && g.key() == game.key()
        }) {
            return Err(t!("Already imported"));
        }
        if let Some((index, original)) = self.editing_shortcut {
            let previous = self
                .custom
                .get_mut(index)
                .filter(|g| g.key() == original && match owner {
                    Some(acct) => g.owner_account_id == Some(acct),
                    None => g.owner_account_id.is_none(),
                })
                .ok_or(t!("No matching games"))?;
            if self.running_shortcuts.lock().unwrap().entries.contains_key(&original) {
                return Err(t!("Running"));
            }
            // Desktop edits keep the live instance and the established logical
            // entity. A newly added record below must never inherit this token.
            game.property_instance = previous.property_instance.clone();
            game.collection_import_owner = previous.collection_import_owner.or(previous.visible_import_owner)
                .filter(|id| Some(*id) == owner);
            if previous.shortcut_entity.is_some() || game.collection_import_owner.is_some() {
                game.shortcut_entity = Some(previous.shortcut_entity.clone().unwrap_or_else(|| previous.property_fingerprint()));
                game.shortcut_revision = previous.shortcut_revision.checked_add(1).ok_or(t!("No matching games"))?;
                game.shortcut_compat = previous.shortcut_compat.clone();
            }
            // A locally entered name has never been approved for plugin metadata.
            if previous.name != game.name {
                if client::STANDALONE_ARM && previous.steam_app_id.is_some() {
                    game.prefix_owner = previous.prefix_owner.or(previous.visible_import_owner);
                }
                game.visible_import_owner = None;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !previous.plugin_wrappers.empty() || !game.plugin_wrappers.empty() {
                self.wrappers_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            *previous = game;
            Ok(index)
        } else {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !game.plugin_wrappers.empty() { self.wrappers_dirty.store(true, std::sync::atomic::Ordering::Relaxed); }
            game.property_instance = ShortcutPropertyInstance::default();
            self.custom.push(game);
            Ok(self.custom.len() - 1)
        }
    }

    /// Current account-private collection projection, not the plugin
    /// metadata view and never a source of Steam/cloud AppIDs.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn collection_shortcut_members(&self, owner: SteamId) -> Vec<CollectionShortcutRow> {
        use client::collections::member_identity::{Member, ShortcutSource};
        if owner == 0 || self.account != Some(owner) { return Vec::new(); }
        let users = self.custom.iter().filter_map(|game| {
            let app_id = game.steam_app_id?;
            if game.owner_account_id != Some(owner)
                || game.collection_import_owner.or(game.visible_import_owner) != Some(owner)
                || !self.visible_to_plugins(app_id) { return None; }
            let entity = game.shortcut_entity.clone().unwrap_or_else(|| game.property_fingerprint());
            let member = Member::Shortcut { owner, app_id, source: ShortcutSource::UserImport, entity };
            member.valid(owner).then(|| CollectionShortcutRow { member, key: game.key(), title: game.name.clone() })
        });
        let plugins = self.visible_plugin_shortcuts_for(Some(owner)).filter_map(|entry| {
            let local::shortcuts::ShortcutOrigin::Plugin { source_plugin, .. } = &entry.origin
                else { return None; };
            let app_id = entry.shortcut.app_id;
            if source_plugin.is_empty() || !self.visible_to_plugins(app_id) {
                return None;
            }
            let (entity, _) = Self::plugin_property_identity(entry);
            let member = Member::Shortcut { owner, app_id, source: ShortcutSource::Plugin, entity };
            member.valid(owner).then(|| CollectionShortcutRow { member, key: entry.key(), title: entry.display_name() })
        });
        users.chain(plugins).collect()
    }

    /// Narrow read-only view for local plugin metadata. Never backfill
    /// shortcuts or expose the launch command, account or filesystem paths.
    pub(crate) fn imported_shortcut_names(&self, owner: SteamId) -> impl Iterator<Item = (AppId, &str)> + '_ {
        let user_rows = self.custom.iter().filter_map(move |game| {
            let id = game.steam_app_id?;
            (owner != 0
                && self.account == Some(owner)
                && game.owner_account_id == Some(owner)
                && game.visible_import_owner == Some(owner)
                && self.visible_to_plugins(id))
                .then_some((id, game.name.as_str()))
        });
        let plugin_rows = self
            .visible_plugin_shortcuts_for((owner != 0 && self.account == Some(owner)).then_some(owner))
            .filter_map(move |entry| {
                let id = entry.shortcut.app_id;
                self.visible_to_plugins(id)
                    .then_some((id, entry.shortcut.name.as_str()))
            });
        user_rows.chain(plugin_rows)
    }

    pub(crate) fn visible_to_plugins(&self, id: AppId) -> bool {
        id != 0 && !self.hidden.contains(&id) && !self.games.get(&id).is_some_and(|settings| settings.private)
    }

    /// Mirrors launch_args_for for regular library titles. Steam's launch
    /// options are only used if the user explicitly copies them into Aurora.
    /// Never return the string itself, even for an active game.
    #[cfg(test)]
    pub(crate) fn empty_user_launch_options(&self, id: AppId) -> bool {
        self.visible_to_plugins(id) && self.game_launch_options(id).is_empty()
    }

    /// Cached root-monitor size, not the page rectangle or a game override.
    pub(crate) fn monitor_pixels(&self) -> Option<egui::Vec2> {
        self.egui.as_ref()?.input_for(egui::ViewportId::ROOT, |input| {
            input.raw.viewports.get(&egui::ViewportId::ROOT)?.monitor_size.map(|size| size * input.pixels_per_point())
        })
    }

    /// A delayed account-switch event must not expose the previous owner's count or rows.
    pub(crate) fn bp_shortcut_count_for(&self, viewer: SteamId) -> Option<usize> {
        (viewer != 0 && self.account == Some(viewer)).then(|| self.shortcut_count())
    }

    pub(crate) fn shortcut_count(&self) -> usize {
        let owner = self.active_shortcut_owner();
        let custom_count = self.custom.iter().filter(|g| self.shortcut_owned_by(g, owner)).count();
        let plugin_count = self.visible_plugin_shortcuts_for(owner).count();
        custom_count + plugin_count
    }

    pub(crate) fn shortcut_rows(&mut self, ctx: &Ctx) -> Vec<ShortcutRow> {
        if ctx.state.account == "demo" {
            return Vec::new();
        }
        if ctx.state.steam_id != 0 && self.account.is_some_and(|a| a != ctx.state.steam_id) {
            return Vec::new();
        }
        self.sync_plugin_shortcuts_for_ctx(ctx, false);
        let owner = if ctx.state.steam_id != 0 {
            Some(ctx.state.steam_id)
        } else {
            self.active_shortcut_owner()
        };
        let running = self.running_shortcuts.lock().unwrap();
        // Emit live plugin shortcuts before user-managed `self.custom` entries so
        // Big Picture import/create focus receipts (which append to `self.custom`
        // and index at `first_new` / `.last()`) remain exact.
        let plugin_rows = self.visible_plugin_shortcuts_for(owner).map(|entry| {
            let key = entry.key();
            ShortcutRow {
                key,
                name: entry.display_name(),
                running: running.entries.contains_key(&key),
                custom_cover: self.plugin_shortcut_cover_url(entry),
            }
        });
        let custom_rows = self
            .custom
            .iter()
            .filter(|g| self.shortcut_owned_by(g, owner))
            .map(|g| {
                let key = g.key();
                ShortcutRow {
                    key,
                    name: g.name.clone(),
                    running: running.entries.contains_key(&key),
                    custom_cover: local::shortcuts::resolve_cover_url(g.custom_cover.as_deref()),
                }
            });
        plugin_rows.chain(custom_rows).collect()
    }

    /// Set, change, or clear (`None` / empty) a custom cover image path for an
    /// Aurora-managed non-Steam shortcut. Stored strictly in Aurora's local
    /// metadata; never mutates Steam's `shortcuts.vdf`.
    pub(crate) fn set_shortcut_cover(&mut self, key: egui::Id, raw_path: Option<&str>) -> Result<Option<String>, &'static str> {
        let owner = self.active_shortcut_owner();
        if let Some(owner) = owner {
            let expected = self.shortcut_property_draft(owner, key).ok_or(t!("No matching games"))?;
            let mut values = expected.values.clone();
            let next = match raw_path {
                None => None,
                Some(raw) => local::shortcuts::validate_cover_path(raw)?.map(|p| p.to_string_lossy().into_owned()),
            };
            values.cover = Some(next.clone());
            self.commit_shortcut_properties(&expected, values)?;
            return Ok(next);
        }
        if self.running_shortcuts.lock().unwrap().entries.contains_key(&key) {
            return Err(t!("Running"));
        }
        if let Some(index) = self.custom.iter().position(|g| {
            let owned = match owner {
                Some(acct) => g.owner_account_id == Some(acct),
                None => g.owner_account_id.is_none(),
            };
            owned && g.key() == key
        }) {
            let next = match raw_path {
                None => None,
                Some(raw) => local::shortcuts::validate_cover_path(raw)?.map(|p| p.to_string_lossy().into_owned()),
            };
            self.custom[index].custom_cover = next.clone();
            return Ok(next);
        }
        let plugin_target = self
            .visible_plugin_shortcuts_for(owner)
            .find(|e| e.key() == key)
            .map(|e| (e.owner, e.shortcut.app_id));
        if let Some((entry_owner, app_id)) = plugin_target {
            let next = match raw_path {
                None => None,
                Some(raw) => local::shortcuts::validate_cover_path(raw)?.map(|p| p.to_string_lossy().into_owned()),
            };
            self.plugin_shortcuts
                .custom_covers
                .insert((entry_owner, app_id), next.clone());
            return Ok(next);
        }
        Err(t!("No matching games"))
    }

    pub(crate) fn running_shortcuts(&self) -> Vec<RunningShortcut> {
        self.running_shortcuts.lock().unwrap().running()
    }

    pub(crate) fn shortcut_run_lease(&self,owner:u64,launch_epoch:u64,serial:u64)->Option<ShortcutRunLease>{
        if self.account!=Some(owner) {return None;}
        let lease=self.running_shortcuts.lock().ok()?.matching_lease(owner,launch_epoch,serial)?.clone();
        lease.is_live().then_some(lease)
    }

    fn shortcut_lease_scope(&self,state:&client::State)->Option<(u64,u64)>{
        (self.account==Some(state.steam_id) && state.steam_id!=0 && state.launch_epoch!=0
            && matches!(state.phase,client::state::Phase::LoggedIn)
            && state.playing.is_none()&&state.launching.is_none()&&state.account!="demo")
            .then_some((state.steam_id,state.launch_epoch))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn take_shortcut_playback_snapshot(&self) -> (Vec<RunningShortcut>, Option<u64>) {
        let mut state = self.running_shortcuts.lock().unwrap();
        (state.running(), state.exited.take())
    }

    fn prefix_entry(&self, key: egui::Id, owner: SteamId) -> Option<(&str, u32)> {
        if owner == 0 || self.account != Some(owner) {
            return None;
        }
        let game = self.custom.iter().find(|g| g.key() == key)?;
        if game.prefix_owner.or(game.visible_import_owner) != Some(owner) {
            return None;
        }
        Some((&game.exe, game.steam_app_id.filter(|&id| id != 0)?))
    }

    pub(crate) fn request_shortcut(&mut self, key: egui::Id, ctx: &egui::Context, cx: &Ctx) -> Result<(), String> {
        if cx.state.account == "demo"
            || (cx.state.steam_id != 0 && self.account.is_some_and(|a| a != cx.state.steam_id))
        {
            return Err(t!("No matching games").to_string());
        }
        if self.prefix_choice.is_some() {
            return Ok(());
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.can_import_shortcuts(cx)
            && let Some((exe, id)) = self.prefix_entry(key, cx.state.steam_id)
            && client::previous_shortcut_prefix(exe, id)
        {
            let owner = cx.state.steam_id;
            self.prefix_choice = Some(ShortcutPrefixChoice {
                owner,
                epoch: cx.state.launch_epoch,
                key,
                history: shortcut_launch_history::Target::capture(self, owner, key),
            });
            ctx.request_repaint();
            return Ok(());
        }
        self.launch_shortcut(key, ctx, self.shortcut_lease_scope(cx.state), None)
    }

    fn take_prefix_choice(&mut self, owner: SteamId, epoch: u64, proceed: bool) -> Option<ShortcutPrefixChoice> {
        let choice = self.prefix_choice.take()?;
        if !proceed || choice.owner != owner || choice.epoch != epoch
            || self.prefix_entry(choice.key, owner).is_none()
        {
            return None;
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if choice.history.as_ref().is_some_and(|shown| {
            shortcut_launch_history::Target::capture(self, owner, choice.key).as_ref() != Some(shown)
        }) {
            return None;
        }
        Some(choice)
    }

    fn prefix_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(choice) = self.prefix_choice.as_ref() else { return };
        let (owner, epoch, key) = (choice.owner, choice.epoch, choice.key);
        if !self.can_import_shortcuts(ctx) || owner != ctx.state.steam_id ||epoch!=ctx.state.launch_epoch|| self.prefix_entry(key, owner).is_none() {
            self.prefix_choice = None;
            return;
        }
        let mut cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let mut proceed = false;
        let modal = ui::widgets::modal(ui.ctx(), egui::Id::unique(("shortcut-prefix", key))).show(ui.ctx(), |ui| {
            ui.set_width(440.0);
            ui.label(w::text_bold(t!("Start in a new environment?"), 19.0, t.text));
            ui.add(egui::Label::new(w::text(t!("An older compatibility folder was found. Its files will stay where they are. Aurora will use a separate environment without importing any saves."), 14.0, t.text_dim)).wrap());
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let back = w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Lg);
                let start = w::button(ui, t, None, t!("Start separately"), w::Kind::Play, w::Size::Lg);
                if !back.has_focus() && !start.has_focus() {
                    back.request_focus();
                }
                cancel |= back.clicked();
                proceed = start.clicked();
            });
        });
        cancel |= modal.should_close();
        if (cancel || proceed)
            && let Some(choice) = self.take_prefix_choice(ctx.state.steam_id, ctx.state.launch_epoch, proceed && !cancel)
            && let Err(error) = self.launch_shortcut(choice.key, ui.ctx(), self.shortcut_lease_scope(ctx.state), Some(choice))
        {
            ctx.toast(format_shortcut_error(&error));
        }
    }

    fn launch_shortcut(&mut self, key: egui::Id, ctx: &egui::Context, scope: Option<(u64, u64)>,
        review: Option<ShortcutPrefixChoice>) -> Result<(), String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        let resolved = self
            .resolve_shortcut_launch_by_key(key)
            .ok_or_else(|| t!("No matching games").to_string())?;
        #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
        let mut history = scope.and_then(|(owner, epoch)| {
            let target = shortcut_launch_history::Target::capture_resolved(self, owner, key, &resolved)?;
            target.matches_review(review.as_ref(), owner, epoch, key).then_some((owner, epoch, target))
        });
        #[cfg(not(all(not(test), target_os = "linux", target_arch = "aarch64")))]
        let _ = review;
        {
            let mut running=self.running_shortcuts.lock().unwrap();
            if running.entries.contains_key(&key) { return Err(t!("Running").to_string()); }
            // Close the old lease before attempting a concurrent foreground
            // launch; a consumer must not borrow its previous sole authority.
            if !running.entries.is_empty(){running.revoke_lease();}
        }
        tracing::debug!(
            app_id = ?resolved.steam_app_id,
            compat_tool = resolved.compat_tool.as_deref(),
            is_plugin = resolved.is_plugin,
            source_plugin = resolved.source_plugin.as_deref(),
            "Launching non-Steam shortcut"
        );
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::odin_session::game_focus_transition(false);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let args = resolved.plugin_wrappers.attach(client::LaunchArgs::user(&resolved.launch_options));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let args = client::LaunchArgs::user(&resolved.launch_options);
        let child = args.start_scoped_non_steam(
            &resolved.exe, resolved.steam_app_id, &resolved.start_dir, resolved.compat_tool.as_deref(),
        )?;
        let Some(child) = child else {
            return Ok(()); // Windows shell launches can have no process handle.
        };
        let launch = RunningShortcut {
            launch_id: SERIAL.fetch_add(1, Ordering::Relaxed),
            pid: child.id(),
            app_id: resolved.steam_app_id.filter(|&id| id != 0),
        };
        // Seal the child identity before handing its unique Child to the waiter.
        #[cfg(all(target_os = "linux",target_arch = "aarch64"))]
        let lease=scope.and_then(|(owner,epoch)|{
            let ticks=shortcut_direct_child_birth(child.id())?;
            ShortcutRunLease::new(owner,epoch,key,launch,ticks,&self.shortcut_lease_lifetime)
        });
        #[cfg(not(all(target_os = "linux",target_arch = "aarch64")))]
        let lease:Option<ShortcutRunLease>={let _=scope;None};
        // Existing stop authorization is independent of the new read/route lease.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let lepton_stop = lepton_stop::Managed::register(&child, self.active_shortcut_owner(), &resolved, launch);
        let running = self.running_shortcuts.clone();
        {
            let mut state = running.lock().unwrap();
            state.started_with_lease(key, launch,lease.clone());
            #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
            if history.as_ref().is_some_and(|(owner, epoch, _)| {
                !state.admit_launch_history(*owner, *epoch, key, launch, ShortcutRunLease::is_live)
            }) {
                history = None;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                if let Some(stop) = lepton_stop {
                    state.lepton_stop = Some(stop);
                }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let wake = crate::odin_layer::Wake::new(ctx);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        wake.request();
        // Launch history is side evidence, not a second launcher. Both confirmation routes
        // reach this single verified child registration; no handle means no history.
        #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
        if let (Some(rt), Some((owner, _, target))) = (&self.rt, history) {
            shortcut_launch_history::record(rt, ctx, owner, target, &self.shortcut_history_login);
        }
        let ctx = ctx.clone();
        ctx.request_repaint();
        std::thread::spawn(move || {
            let confirmed = wait_for_shortcut(child,lease);
            running.lock().unwrap().finished(key, launch.launch_id, confirmed);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            wake.request();
            ctx.request_repaint();
        });
        Ok(())
    }

    fn plugin_shortcut_page(&mut self, key: egui::Id, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(entry) = self
            .visible_plugin_shortcuts_for(self.active_shortcut_owner())
            .find(|e| e.key() == key)
            .cloned()
        else {
            self.plugin_selected = None;
            return;
        };
        let resolved = self.resolve_plugin_shortcut_launch(&entry);
        let cover_url = self.plugin_shortcut_cover_url(&entry);
        let display_name = entry.display_name();
        ui.add_space(28.0);
        w::centered(ui, 900.0, 32.0, |ui| {
            if let Some(cover_url) = cover_url {
                let (rect, _) = ui.allocate_exact_size(vec2(160.0, 240.0), egui::Sense::hover());
                if !w::paint_cover(ui, rect, &cover_url, t.corner()) {
                    ui.painter().rect_filled(rect, t.corner(), t.raised);
                }
                ui.add_space(12.0);
            }
            let badge = resolved.source_plugin.as_deref().unwrap_or(t!("Non-Steam game"));
            w::pill(ui, badge, t.text_dim, t.raised);
            ui.label(w::text_bold(&display_name, 32.0, t.text));
            ui.label(w::text(&resolved.exe, 13.0, t.text_faint).monospace());
            if !resolved.start_dir.is_empty() {
                ui.label(w::text(format!("{} · {}", t!("Working directory"), resolved.start_dir), 13.0, t.text_dim));
            }
            if let Some(compat) = resolved.compat_tool.as_deref() {
                ui.label(w::text(format!("{} · {}", t!("Compatibility"), compat), 13.0, t.text_dim));
            }
            ui.add_space(16.0);
            ui.horizontal_wrapped(|ui| {
                let running = self.running_shortcuts.lock().unwrap().entries.contains_key(&key);
                let label = if running { t!("Running") } else { t!("Play") };
                if w::button(ui, t, Some(icons::PLAY), label, w::Kind::Play, w::Size::Lg).clicked()
                    && !running && let Err(e) = self.request_shortcut(key, ui.ctx(), ctx)
                {
                    ctx.toast(format_shortcut_error(&e));
                }
                if let Some(dir) = std::path::Path::new(resolved.exe.trim().trim_matches('"')).parent() {
                    if w::button(ui, t, Some(icons::FOLDER), t!("Browse local files"), w::Kind::Secondary, w::Size::Lg).clicked() {
                        local::open_folder(dir);
                    }
                }
                #[cfg(not(windows))]
                if let Some(pfx) = client::non_steam_compat_data(&resolved.exe, resolved.steam_app_id) {
                    if w::button(ui, t, Some(icons::FOLDER), t!("Browse Proton prefix"), w::Kind::Secondary, w::Size::Lg).clicked() {
                        local::open_folder(&pfx);
                    }
                }
            });
        });
    }

    fn custom_page(&mut self, i: usize, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(g) = self
            .custom
            .get(i)
            .filter(|g| self.shortcut_belongs_to_active_account(g))
            .cloned()
        else {
            self.custom_selected = None;
            return;
        };
        let mut remove = false;
        ui.add_space(28.0);
        w::centered(ui, 900.0, 32.0, |ui| {
            if let Some(cover_url) = local::shortcuts::resolve_cover_url(g.custom_cover.as_deref()) {
                let (rect, _) = ui.allocate_exact_size(vec2(160.0, 240.0), egui::Sense::hover());
                if !w::paint_cover(ui, rect, &cover_url, t.corner()) {
                    ui.painter().rect_filled(rect, t.corner(), t.raised);
                }
                ui.add_space(12.0);
            }
            w::pill(ui, t!("Non-Steam game"), t.text_dim, t.raised);
            ui.label(w::text_bold(&g.name, 32.0, t.text));
            ui.label(w::text(&g.exe, 13.0, t.text_faint).monospace());
            if !g.start_dir.is_empty() {
                ui.label(w::text(format!("{} · {}", t!("Working directory"), g.start_dir), 13.0, t.text_dim));
            }
            ui.add_space(16.0);
            ui.horizontal_wrapped(|ui| {
                let running = self.running_shortcuts.lock().unwrap().entries.contains_key(&g.key());
                let label = if running { t!("Running") } else { t!("Play") };
                if w::button(ui, t, Some(icons::PLAY), label, w::Kind::Play, w::Size::Lg).clicked()
                    && !running && let Err(e) = self.request_shortcut(g.key(), ui.ctx(), ctx)
                {
                    ctx.toast(format_shortcut_error(&e));
                }
                if ui.add_enabled_ui(!running, |ui| w::button(ui, t, None, t!("Edit shortcut"), w::Kind::Secondary, w::Size::Lg)).inner.clicked() {
                    self.editing_shortcut = Some((i, g.key()));
                    self.adding = Some(g.clone());
                }
                if let Some(dir) = std::path::Path::new(g.exe.trim().trim_matches('"')).parent() {
                    if w::button(ui, t, Some(icons::FOLDER), t!("Browse local files"), w::Kind::Secondary, w::Size::Lg).clicked() {
                        local::open_folder(dir);
                    }
                }
                #[cfg(not(windows))]
                if let Some(pfx) = client::non_steam_compat_data(&g.exe, g.steam_app_id) {
                    if w::button(ui, t, Some(icons::FOLDER), t!("Browse Proton prefix"), w::Kind::Secondary, w::Size::Lg).clicked() {
                        local::open_folder(&pfx);
                    }
                }
                if ui.add_enabled_ui(!running, |ui| w::button(ui, t, Some(icons::TRASH), t!("Remove from library"), w::Kind::Danger, w::Size::Lg)).inner.clicked() {
                    remove = true;
                }
            });
        });
        if remove {
            if self.custom.get(i).is_some_and(|g| self.shortcut_belongs_to_active_account(g)) {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !self.custom[i].plugin_wrappers.empty() { self.wrappers_dirty.store(true, std::sync::atomic::Ordering::Relaxed); }
                if let Some(owner) = self.active_shortcut_owner() {
                    let entity = self.custom[i].property_draft(owner).entity;
                    if self.shortcut_property_book.records.contains_key(&entity) {
                        let mut next = self.shortcut_property_book.clone();
                        next.records.remove(&entity);
                        #[cfg(not(test))]
                        if self.shortcut_property_book.commit(&client::store::config_dir(), &next).is_err() {
                            ctx.toast("Could not save shortcut properties.");
                            return;
                        }
                        self.shortcut_property_book = next;
                    }
                }
                self.custom.remove(i);
            }
            self.custom_selected = None;
        }
    }

    fn home(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let now = playtime_unix_now();
        let mut recent: Vec<_> = crate::offline_ui::personal_games(ctx.state, ctx.local)
            .iter()
            .filter(|g| valid_playtime_date(g.last_played, now).is_some())
            .collect();
        recent.sort_by_key(|g| (std::cmp::Reverse(g.last_played), g.app_id));
        // Recent games across the whole authenticated account (installed or not).
        let mut account_recent: Vec<(AppId, &str, u64)> = match personal_recent_rows(ctx.state) {
            Some(list) if !list.is_empty() => list.iter().filter_map(|g| Some((g.app_id, g.name.as_str(),
                valid_playtime_date(g.last_played, now)?))).collect(),
            _ => recent.iter().filter_map(|g| Some((g.app_id, g.name.as_str(),
                valid_playtime_date(g.last_played, now)?))).collect(),
        };
        account_recent.sort_by_key(|g| (std::cmp::Reverse(g.2), g.0));

        egui::ScrollArea::vertical().id_salt("lib-home").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(24.0);
            w::centered(ui, 1400.0, 28.0, |ui| {
                self.whats_new(ui, t, ctx, &account_recent);
                // Continue playing.
                if let Some(g) = recent.first() {
                    let width = ui.available_width();
                    let (rect, resp) = ui.allocate_exact_size(vec2(width, 300.0), Sense::click());
                    let r = t.corner();
                    if !w::paint_cover_first(ui, rect, &[&art::hero(g.app_id), &art::header(g.app_id)], r) {
                        w::skeleton(ui, t, rect, r);
                    }
                    w::fade_right_rounded(ui, rect, Color32::from_black_alpha(200), 0.65, r);
                    w::fade_down_rounded(ui, rect, Color32::from_black_alpha(160), 0.4, r);
                    let inner = rect.shrink(32.0);
                    ui.painter().text(inner.left_top(), Align2::LEFT_TOP, t!("CONTINUE PLAYING"), w::font_bold(12.0), t.accent);
                    let logo = Rect::from_min_max(inner.left_top() + vec2(0.0, 28.0), inner.left_bottom() + vec2(380.0, -66.0));
                    if !w::paint_contain(ui, logo, &art::logo(g.app_id), Align2::LEFT_BOTTOM) {
                        ui.painter().text(logo.left_bottom(), Align2::LEFT_BOTTOM, &g.name, w::font_bold(34.0), Color32::WHITE);
                    }
                    let btn = Rect::from_min_size(inner.left_bottom() - vec2(0.0, 48.0), vec2(150.0, 48.0));
                    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(btn.min, vec2(600.0, 48.0))).layout(Layout::left_to_right(Align::Center)));
                    let playing = ctx.state.playing == Some(g.app_id);
                    let g: InstalledGame = (*g).clone();
                    self.play_button(&mut c, t, ctx, &g);
                    c.add_space(12.0);
                    if let Some(m) = crate::offline_ui::play_history(ctx.state, &ctx.local.accounts, g.app_id, Some(&g)).minutes {
                        c.label(w::text_medium(t!("{time} played", time = ui::playtime(m)), 14.0, Color32::from_white_alpha(220)));
                    }
                    self.game_menu(t, ctx, &resp, g.app_id, true, playing);
                    if resp.clicked() {
                        self.selected = Some(g.app_id);
                    }
                    ui.add_space(30.0);
                }

                // Recent games shelf: everything played lately, installed or not.
                let first = recent.first().map(|g| g.app_id);
                let shelf: Vec<&(AppId, &str, u64)> = account_recent.iter().filter(|g| Some(g.0) != first).collect();
                if !shelf.is_empty() {
                    w::section(ui, t, t!("Recent games"), None);
                    // As many 2:3 covers as fit; a full row is widened a little so it
                    // ends at the right edge, like the cards above it.
                    let (gap, base) = (16.0, 170.0);
                    let avail = ui.available_width();
                    let per = (((avail + gap) / (base + gap)).floor() as usize).max(1);
                    let width = if shelf.len() >= per { ((avail - gap * (per - 1) as f32) / per as f32).floor() } else { base };
                    let size = vec2(width, width * 1.5);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        for (id, name, when) in shelf.into_iter().take(per) {
                            let installed = ctx.local.games.iter().any(|g| g.app_id == *id);
                            ui.vertical(|ui| {
                                ui.set_width(size.x);
                                let r = w::game_tile(ui, t, &art::capsule(*id), &art::header(*id), name, installed, size);
                                self.game_menu(t, ctx, &r, *id, installed, ctx.state.playing == Some(*id));
                                if r.clicked() {
                                    self.selected = Some(*id);
                                }
                                ui.label(w::text(ui::ago(*when), 12.0, t.text_faint));
                            });
                        }
                    });
                    ui.add_space(26.0);
                }

                // All games grid.
                let items = self.filtered(ctx);
                let heading = if self.adv.kinds.len() == 1 && self.adv.kinds.contains("music") {
                    format!("{} ({})", t!("Soundtracks"), items.len())
                } else {
                    t!("All games ({n})", n = items.len())
                };
                ui.horizontal(|ui| {
                    ui.label(w::text_bold(heading, 18.0, t.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(egui::Slider::new(&mut self.tile, 110.0..=220.0).show_value(false)).on_hover_text(t!("Tile size"));
                        ui.label(w::text(icons::GRID, 15.0, t.text_faint));
                        ui.add_space(10.0);
                        w::segmented(ui, t, &mut self.sort, &[(Sort::Name, t!("Name")), (Sort::Recent, t!("Recent")), (Sort::Playtime, t!("Hours")), (Sort::Size, t!("Size"))]);
                        ui.label(w::text(t!("Sort"), 13.0, t.text_faint));
                    });
                });
                ui.add_space(12.0);
                if items.is_empty() {
                    if ctx.state.apps.is_none() {
                        w::loading(ui, t, t!("Loading your library…"));
                    } else {
                        w::empty(ui, t, icons::SEARCH, t!("No games match"), t!("Try a different search or filter."));
                    }
                    return;
                }
                let size = vec2(self.tile, self.tile * 1.5);
                let gap = 16.0;
                let cols = (((ui.available_width() + gap) / (size.x + gap)).floor() as usize).max(1);
                let label_height = ui.fonts_mut(|fonts| fonts.row_height(&w::font_medium(13.0)));
                let row_height = size.y + 6.0 + label_height;
                for row in items.chunks(cols) {
                    if w::skip_offscreen_row(ui, row_height) {
                        ui.add_space(10.0);
                        continue;
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for e in row {
                            ui.vertical(|ui| {
                                ui.set_width(size.x);
                                ui.spacing_mut().item_spacing.y = 6.0;
                                let r = w::game_tile(ui, t, &art::capsule(e.app_id), &art::header(e.app_id), e.name, e.installed.is_some(), size);
                                self.game_menu(t, ctx, &r, e.app_id, e.installed.is_some(), ctx.state.playing == Some(e.app_id));
                                if r.clicked() {
                                    self.selected = Some(e.app_id);
                                }
                                ui.add(egui::Label::new(w::text_medium(e.name, 13.0, if e.installed.is_some() { t.text } else { t.text_dim })).truncate());
                            });
                        }
                    });
                    ui.add_space(10.0);
                }
                ui.add_space(30.0);
            });
        });
    }

    fn game_page(&mut self, id: AppId, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let owned = ctx.state.apps.as_ref().and_then(|apps| apps.get(&id)).filter(|app| !app.is_dlc());
        let mut installs = ctx.local.games.iter().filter(|game| game.app_id == id);
        // Match entries(): use the last install for owned apps and the first
        // for apps that are only present on disk.
        let installed = if owned.is_some() { installs.next_back() } else { installs.next() };
        let Some(name) = owned.map(|app| &app.name).or_else(|| installed.map(|game| &game.name)) else {
            self.selected = None;
            return;
        };
        let (name, installed, owned) = (name.clone(), installed.cloned(), owned.cloned());
        let download = download_status_for_copy(ctx.state, id, installed.as_ref())
            .filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
            .cloned();
        let queued = queued_download_for_copy(ctx.state, id, installed.as_ref());
        let soundtrack = is_soundtrack_app(ctx, id);

        egui::ScrollArea::vertical().id_salt(("game", id)).auto_shrink([false, false]).show(ui, |ui| {
            // Hero with logo.
            let full = ui.available_width();
            let (hero, _) = ui.allocate_exact_size(vec2(full, 340.0), Sense::hover());
            if !w::paint_cover_first(ui, hero, &[&props::hero(id), &art::header(id)], CornerRadius::ZERO) {
                w::placeholder(ui, t, hero, "", CornerRadius::ZERO);
            }
            w::fade_down(ui, hero, t.bg, 0.5);
            let logo = Rect::from_min_max(hero.left_top() + vec2(40.0, 60.0), hero.left_bottom() + vec2(460.0, -30.0));
            if !w::paint_contain(ui, logo, &props::logo(id), Align2::LEFT_BOTTOM) {
                ui.painter().text(logo.left_bottom(), Align2::LEFT_BOTTOM, &name, w::font_bold(40.0), Color32::WHITE);
            }

            let mut preview = None;
            // Play bar.
            egui::Frame::new().fill(t.chrome).corner_radius(t.corner()).inner_margin(Margin::symmetric(20, 14)).outer_margin(Margin::symmetric(24, 0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let playing = ctx.state.playing == Some(id);
                    if let Some(d) = &download {
                        self.download_bar(ui, t, ctx, id, d);
                    } else if queued {
                        ui.add_enabled_ui(false, |ui| w::button(ui, t, Some(icons::CLOCK), t!("Queued"), w::Kind::Secondary, w::Size::Lg));
                    } else {
                        match &installed {
                            Some(_) if self.uninstalling.contains_key(&id) => {
                                let p = self.uninstalling[&id].progress.fraction();
                                uninstall_bar(ui, t, p);
                            }
                            Some(_) if ctx.state.moving.contains_key(&id) => {
                                let p = ctx.state.moving[&id].fraction();
                                busy_bar(ui, t, t!("Moving… {pct}%", pct = (p * 100.0).round() as u32), p);
                            }
                            Some(_) if ctx.state.backing_up.contains_key(&id) => {
                                let p = ctx.state.backing_up[&id].fraction();
                                busy_bar(ui, t, t!("Backing up… {pct}%", pct = (p * 100.0).round() as u32), p);
                            }
                            Some(g) if soundtrack => {
                                // Steam soundtracks are files to open, not games to launch.
                                if w::button(ui, t, Some(icons::FOLDER), t!("Browse files"), w::Kind::Secondary, w::Size::Lg).clicked() {
                                    local::open_folder(&soundtrack_browse_dir(ctx, id, &g));
                                }
                            }
                            Some(_) if playing => {
                                let offer = LibraryStop::offered(ctx.state, id);
                                let response = ui.push_id(("library-detail-stop", id), |ui| {
                                    ui.add_enabled_ui(offer.is_some(), |ui| {
                                        w::button(ui, t, Some(icons::X), LibraryStop::label(ctx.state, id), w::Kind::Danger, w::Size::Lg)
                                    }).inner
                                }).inner.on_hover_text(t!("Close the game")).on_disabled_hover_text(LibraryStop::unavailable_text(ctx.state, id));
                                if let Some(command) = activate_library_stop(ui, &response, offer, false)
                                    .and_then(|original| original.command(ctx.state))
                                {
                                    ctx.send(command);
                                }
                            }
                            Some(g) if update_blocks_play(ctx.state, g, || self.needs_update(ctx, g)) => {
                                if w::button(ui, t, Some(icons::DOWNLOAD), t!("Update"), w::Kind::Primary, w::Size::Lg).clicked() {
                                    self.queue_install(ctx, id, Some(g.library.clone()));
                                }
                            }
                            Some(g) if ctx.state.launch_preparation_for(id, &g.install_dir).is_some_and(|r| {
                                use client::LaunchPreparationStage::*;
                                !matches!(r.stage, ShaderCompiled | ShaderDegraded | ShaderNotStarted
                                    | ShaderSkipped | ShaderReaped | InstallCompleted | InstallFailed
                                    | InstallPartial { .. } | InstallExecutedUnconfirmed { .. })
                            }) => {
                                use client::LaunchPreparationStage::*;
                                if let Some(receipt) = ctx.state.launch_preparation_for(id, &g.install_dir) {
                                    match receipt.stage {
                                        InstallPreparing => busy_bar(ui, t, t!("Running install script…").to_string(), 0.0),
                                        ShaderCompiling { done, total } => {
                                            compile_bar(ui, t, done, total);
                                            if let Some(ticket) = receipt.skip.clone() {
                                                ui.add_space(8.0);
                                                if w::button(ui, t, None, t!("Skip"), w::Kind::Secondary, w::Size::Lg)
                                                    .on_hover_text(t!("Start the game now; it compiles what's missing while you play")).clicked()
                                                {
                                                    ctx.send(Command::SkipShaderCompileScoped { ticket });
                                                }
                                            }
                                        }
                                        ShaderSkipRequested | ShaderReaping => {
                                            busy_bar(ui, t, t!("Finishing…").to_string(), 0.0);
                                        }
                                        ShaderReapFailed => {
                                            ui.label(t!("Could not stop the shader worker."));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            Some(_) if ctx.state.install_script.contains_key(&id) => {
                                let step = &ctx.state.install_script[&id];
                                let label = if step.is_empty() { t!("Running install script…").to_string() } else { t!("Running install script: {step}", step = step) };
                                busy_bar(ui, t, label, 0.0);
                            }
                            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                            Some(_) if ctx.state.shader_compiling.contains_key(&id) => {
                                let (done, total) = ctx.state.shader_compiling[&id];
                                compile_bar(ui, t, done, total);
                                ui.add_space(8.0);
                                if w::button(ui, t, None, t!("Skip"), w::Kind::Secondary, w::Size::Lg).on_hover_text(t!("Start the game now; it compiles what's missing while you play")).clicked() {
                                    ctx.send(Command::SkipShaderCompile { app_id: id });
                                }
                            }
                            Some(_) if shows_current_cloud_sync(ctx.state, id) => {
                                // Only a current sync can replace the primary control.
                                ui.add_enabled_ui(false, |ui| w::button(ui, t, Some(icons::CLOUD_CHECK), t!("Syncing Steam Cloud…"), w::Kind::Play, w::Size::Lg));
                                ui.add(egui::Spinner::new().color(t.accent));
                            }
                            Some(_game) if ctx.state.launching == Some(id) => {
                                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                                if let Some(original) = ctx.state.pending_launch_cancel_for_copy(_game) {
                                    let response = ui.push_id(("library-cancel", original.turn_key()), |ui|
                                        w::button(ui, t, Some(icons::X), t!("Launching…"), w::Kind::Danger, w::Size::Lg))
                                        .inner.on_hover_text(t!("Cancel"));
                                    if response.clicked() && ctx.state.accepts_pending_launch_cancel_for_copy(&original, _game) {
                                        ctx.send(Command::cancel_launch(original));
                                    }
                                } else {
                                    ui.add_enabled_ui(false, |ui|
                                        w::button(ui, t, Some(icons::CLOCK), t!("Launching…"), w::Kind::Secondary, w::Size::Lg));
                                }
                                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                                if w::button(ui, t, Some(icons::X), t!("Launching…"), w::Kind::Danger, w::Size::Lg).on_hover_text(t!("Cancel")).clicked() {
                                    ctx.send(Command::StopGame { app_id: id });
                                }
                                ui.add(egui::Spinner::new().color(t.accent));
                            }
                            Some(g) => {
                                let r = w::button(ui, t, Some(icons::PLAY), t!("Play"), w::Kind::Play, w::Size::Lg);
                                if r.clicked() {
                                    let args = self.launch_args_for(id);
                                    self.launch_or_notice(ctx, id, g.install_dir.clone(), args);
                                }
                            }
                            None if owned.is_some() => {
                                if w::button(ui, t, Some(icons::DOWNLOAD), t!("Install"), w::Kind::Primary, w::Size::Lg).clicked() {
                                    self.open_install_dialog(ctx, id);
                                }
                            }
                            None => {
                                if w::button(ui, t, Some(icons::STORE), t!("Store page"), w::Kind::Primary, w::Size::Lg).clicked() {
                                    ctx.navigate("store", Some(format!("app:{id}")));
                                }
                            }
                        }
                        ui.add_space(22.0);
                        let history = crate::offline_ui::play_history(ctx.state, &ctx.local.accounts, id, installed.as_ref());
                        if installed.is_some() || history.minutes.is_some() || history.last.is_some() {
                            w::stat(ui, t, t!("Last played"), &history.last_label());
                            ui.add_space(20.0);
                            crate::offline_ui::playtime_stat(ui, t, ctx.state, id, &history);
                            ui.add_space(20.0);
                        }
                        if !soundtrack
                            && let Some(recent) = self.recent_playtime_label(ui.ctx(), ctx.state, id)
                        {
                            w::stat(ui, t, t!("Play time"), &recent);
                            ui.add_space(20.0);
                        }
                        if let Some(g) = &installed {
                            w::stat(ui, t, t!("Size"), &ui::bytes(g.size_on_disk));
                            // Where the game's Steam features come from (see docs/steam-compatibility.md).
                            // Worked out in the background: reading the install folder
                            // would hold up the frame (the stat appears a moment later).
                            let mode = (!soundtrack).then(|| owned.as_ref().and_then(|o| client::launch_mode_peek(o, &g.install_dir))).flatten();
                            if !soundtrack && owned.is_some() && mode.is_none() && viewport_visible(ui) {
                                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                            }
                            if !soundtrack && client::STANDALONE_ARM && owned.is_some() {
                                preview = Some(launch_hint::preview(mode.as_ref()));
                            } else if let Some(mode) = mode {
                                let (mode, why) = match mode {
                                    client::LaunchMode::Aurora => (t!("Aurora"), t!("Achievements, cloud saves and friends work through Aurora.").to_string()),
                                    client::LaunchMode::OfficialSteam { anti_cheat } => (if anti_cheat == client::STEAM_DRM { t!("Runs through Steam (Steam DRM)") } else if cfg!(windows) { t!("Runs through Steam (anti-cheat)") } else { t!("Runs through Steam") }, t!("Uses {name}: starts through the official Steam client, which opens in the background.", name = anti_cheat)),
                                    client::LaunchMode::HeadlessHost { .. } => (t!("Your Steam (no window)"), t!("Starts a limited, windowless instance of your own installed Steam in the background, with no store or friends. It signs in and closes when the game does.").to_string()),
                                    client::LaunchMode::NoSteam { reason } => (t!("Starts without Steam"), i18n::tr_dyn(&reason)),
                                };
                                ui.add_space(20.0);
                                ui.scope(|ui| w::stat(ui, t, t!("Steam features"), mode)).response.on_hover_text(why);
                            }
                        } else if let Some(o) = &owned {
                            let platform = client::download::default_platform(o);
                            let size = self.current_install_estimate(ctx, id, platform)
                                .bytes().total.filter(|&size| size > 0)
                                .map(|size| format!("≈ {}", ui::bytes(size)))
                                .unwrap_or_else(|| t!("Unknown").to_owned());
                            w::stat(ui, t, t!("Download size"), &size);
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let fav = self.favorites.contains(&id);
                        let heart = w::icon_button(ui, t, icons::HEART, if fav { t!("Remove from favorites") } else { t!("Add to favorites") }, fav, 0);
                        if heart.clicked() {
                            if !self.favorites.remove(&id) {
                                self.favorites.insert(id);
                            }
                            self.bump_collections_rev();
                        }
                        if w::icon_button(ui, t, icons::GEAR, t!("Properties…"), false, 0).clicked() {
                            self.props = Some(props::Props { app: id, tab: props::PropTab::General, ..Default::default() });
                        }
                        let more = w::icon_button(ui, t, icons::DOTS, t!("Manage"), false, 0);
                        egui::Popup::menu(&more).width(240.0).show(|ui| self.manage_menu(ui, t, ctx, id, installed.as_ref()));
                        ctx.game_actions(id, ui);
                        if self.cloud_enabled(id) && owned.as_ref().is_some_and(|game| game.cloud.is_some()) {
                            crate::offline_ui::cloud_pending(ui, t, ctx.state, id);
                        }
                    });
                });
            });
            ui.add_space(10.0);
            if !soundtrack && let Some(app) = &owned {
                let labels = compat_label::compatibility_summary(app.deck, preview.as_deref());
                egui::Frame::new().outer_margin(Margin::symmetric(24, 0)).show(ui, |ui| {
                    ui.label(w::text(&labels.official_deck_badge, 14.0, t.text_dim));
                    if client::STANDALONE_ARM {
                        ui.add(egui::Label::new(w::text(&labels.odin3_runtime_note, 14.0, t.text_dim)).wrap());
                    }
                });
                ui.add_space(8.0);
            }
            self.family_line(ui, t, ctx, id);

            // Link row (like Steam's under the play bar).
            egui::Frame::new().outer_margin(Margin::symmetric(24, 0)).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    let link = |ui: &mut Ui, icon: &str, label: &str| w::button(ui, t, Some(icon), label, w::Kind::Secondary, w::Size::Sm).clicked();
                    if link(ui, icons::STORE, t!("Store page")) {
                        ctx.navigate("store", Some(format!("app:{id}")));
                    }
                    if link(ui, icons::THUMBS_UP, t!("Reviews")) {
                        let name = ctx.state.app_name(id).unwrap_or_default().to_string();
                        self.reviews = Some(super::reviews::ReviewWindow::new(id, &name, true, false));
                    }
                    if link(ui, icons::PUZZLE, t!("Workshop")) {
                        ctx.navigate("workshop", Some(id.to_string()));
                    }
                    for (icon, label, page) in [
                        (icons::USERS_THREE, t!("Community hub"), "hub"),
                        (icons::CHATS, t!("Discussions"), "discussions"),
                        (icons::SCROLL, t!("Guides"), "guides"),
                        (icons::TROPHY, t!("Achievements"), "achievements"),
                    ] {
                        if link(ui, icon, label) {
                            ctx.navigate(page, Some(id.to_string()));
                        }
                    }
                    if link(ui, icons::QUESTION, t!("Support")) {
                        ctx.navigate("support", Some(format!("game:{id}")));
                    }
                    // The Market has no native page yet.
                    if w::button(ui, t, Some(icons::EXTERNAL), t!("Market"), w::Kind::Ghost, w::Size::Sm).on_hover_text(t!("Opens in your browser")).clicked() {
                        crate::links::open_http(&format!("https://steamcommunity.com/market/search?appid={id}"));
                    }
                });
            });
            ui.add_space(18.0);

            w::centered(ui, 1300.0, 24.0, |ui| {
                // Two columns when there's room, stacked in a narrow window
                // (the window can also be tiny for a moment, e.g. while restoring).
                let total = ui.available_width();
                let side = (total * 0.32).clamp(280.0, 400.0);
                if total >= 720.0 {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 24.0;
                        ui.vertical(|ui| {
                            ui.set_width(total - side - 24.0);
                            self.dlc_strip(ui, t, ctx, id);
                            self.updates_feed(ui, t, id);
                        });
                        ui.vertical(|ui| {
                            ui.set_width(side);
                            self.side_panels(ui, t, ctx, id, installed.as_ref(), owned.as_ref());
                        });
                    });
                } else {
                    self.side_panels(ui, t, ctx, id, installed.as_ref(), owned.as_ref());
                    ui.add_space(16.0);
                    self.dlc_strip(ui, t, ctx, id);
                    self.updates_feed(ui, t, id);
                }
                ui.add_space(40.0);
            });
        });
        self.dialogs(ui, t, ctx, id, &name, installed.as_ref());
    }

    fn download_bar(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId, d: &model::DownloadStatus) {
        let label = i18n::tr_dyn(d.activity());
        ui.vertical(|ui| {
            ui.set_width(380.0);
            ui.horizontal(|ui| {
                ui.label(w::text_semibold(label, 14.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // Like Steam: an update shows only its own size.
                    let (done, total) = d.shown();
                    ui.label(w::text(format!("{} / {}", ui::bytes(done), ui::bytes(total)), 12.5, t.text_dim));
                });
            });
            w::progress(ui, t, d.fraction(), 380.0);
            // Network and disk separately (they differ a lot: reused data
            // and buffered writes hit the disk without coming over the network).
            if !d.verifying() {
                ui.label(w::text(t!("Network {net}/s · Disk {disk}/s", net = ui::bytes(d.speed), disk = ui::bytes(d.disk_speed)), 12.0, t.text_faint));
            }
        });
        if t.name.eq_ignore_ascii_case("Metro") {
            ui.add_space(8.0);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !super::downloads::held_ui::active_controls(d, ctx.state.held.worker()) { return; }
        if d.verifying() {
            if w::icon_button(ui, t, icons::X, t!("Cancel"), false, 0).clicked() {
                ctx.send(Command::CancelVerify { app_id: id });
            }
            return;
        }
        if d.paused {
            if w::icon_button(ui, t, icons::PLAY, t!("Resume"), false, 0).clicked() {
                ctx.send(Command::ResumeDownload { app_id: id });
            }
        } else if w::icon_button(ui, t, "\u{E39E}", t!("Pause"), false, 0).clicked() {
            ctx.send(Command::PauseDownload { app_id: id });
        }
        if w::icon_button(ui, t, icons::X, t!("Cancel"), false, 0).clicked() {
            ctx.send(Command::CancelDownload { app_id: id });
        }
    }

    fn manage_menu(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId, installed: Option<&InstalledGame>) {
        ui.set_min_width(240.0);
        w::menu_spacing(ui);
        let item = |ui: &mut Ui, icon: &str, label: &str, color: Color32| w::menu_item_tinted(ui, t, icon, label, (color != t.text).then_some(color)).clicked();
        let music = is_soundtrack_app(ctx, id);
        if let Some(g) = installed {
            if music {
                // Soundtracks are read-only audio content: browsing is the only
                // useful action here; never expose game management on them.
                if item(ui, icons::FOLDER, t!("Browse local files"), t.text) {
                    local::open_folder(&soundtrack_browse_dir(ctx, id, g));
                }
            } else {
                if item(ui, icons::DESKTOP, t!("Add desktop shortcut"), t.text) {
                    self.add_shortcut(ctx, id, g);
                }
                if item(ui, icons::FOLDER, t!("Browse local files"), t.text) {
                    local::open_folder(&g.install_dir);
                }
                #[cfg(not(windows))]
                if let Some(dir) = local::compat::prefix_dir(&g.install_dir, id) {
                    if item(ui, icons::FOLDER, t!("Browse Proton prefix"), t.text) {
                        local::open_folder(&dir);
                    }
                }
                if item(ui, icons::SHIELD, t!("Verify game files"), t.text) {
                    self.start_verify(ctx, g);
                }
                if item(ui, icons::DRIVES, t!("Move install folder…"), t.text) {
                    let name = ctx.state.app_name(id).map(String::from).unwrap_or_else(|| g.name.clone());
                    self.storage_dialog = Some(super::storage_ui::StorageDialog::Move(super::storage_ui::MoveDialog::new(g.clone(), name, ctx)));
                }
                if item(ui, icons::PACKAGE, t!("Back up game files…"), t.text) {
                    let name = ctx.state.app_name(id).map(String::from).unwrap_or_else(|| g.name.clone());
                    self.storage_dialog = Some(super::storage_ui::StorageDialog::Backup(super::storage_ui::BackupDialog::new(g.clone(), name)));
                }
            }
        }
        if music {
            if item(ui, icons::STORE, t!("Store page"), t.text) {
                ctx.navigate("store", Some(format!("app:{id}")));
            }
        } else {
            if item(ui, icons::RESTORE, t!("Restore game backup…"), t.text) {
                self.storage_dialog = Some(super::storage_ui::StorageDialog::Restore(super::storage_ui::RestoreDialog::new(ctx)));
            }
            #[cfg(not(windows))]
            proton_submenu(ui, t, ctx, id);
            if item(ui, icons::SLIDERS, t!("Properties…"), t.text) {
                self.props = Some(props::Props { app: id, tab: props::PropTab::General, ..Default::default() });
            }
        }
        if item(ui, icons::INFO, t!("Get help with this game"), t.text) {
            ctx.navigate("support", Some(format!("game:{id}")));
        }
        if let Some(game)=installed.filter(|_|!music) {
            w::menu_separator(ui, t);
            if item(ui, icons::TRASH, t!("Uninstall…"), t.danger) {
                self.open_classic_uninstall(ctx,game);
            }
        }
    }

    /// DLC owned for this game, as a horizontal strip.
    fn dlc_strip(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId) {
        let dlc: Vec<(AppId, String)> = ctx
            .state
            .apps
            .as_ref()
            // Like Steam: only DLC with a store page. Free "DLC" such as Dota 2's
            // Vulkan support stays in Properties, not on the game's page.
            .map(|a| a.values().filter(|d| d.is_dlc() && d.parent == Some(id) && d.store_assets).map(|d| (d.app_id, d.name.clone())).collect())
            .unwrap_or_default();
        if dlc.is_empty() {
            return;
        }
        egui::Frame::new().fill(t.surface).stroke(Stroke::new(1.0, t.accent_2.gamma_multiply(0.5))).corner_radius(t.corner()).inner_margin(Margin::same(12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::text_bold(t!("YOUR DLC ({n})", n = dlc.len()), 12.0, t.text_dim));
            ui.add_space(6.0);
            egui::ScrollArea::horizontal().id_salt(("dlc", id)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (d, name) in &dlc {
                        let (r, resp) = ui.allocate_exact_size(vec2(220.0, 103.0), Sense::click());
                        // DLC without its own art shows the game's, with a DLC badge and the name, like Steam.
                        let url = art::header(*d);
                        if !w::paint_cover(ui, r, &url, t.corner_small()) {
                            if w::image_state(ui, &url) == w::ImageState::Missing {
                                w::image_or_skeleton(ui, t, r, &art::header(id), t.corner_small());
                                let shade = egui::Rect::from_min_max(egui::pos2(r.left(), r.bottom() - 30.0), r.max);
                                ui.painter().rect_filled(shade, egui::CornerRadius { sw: t.corner_small().sw, se: t.corner_small().se, nw: 0, ne: 0 }, Color32::from_black_alpha(190));
                                let galley = ui.painter().layout(name.clone(), w::font_semibold(12.5), Color32::WHITE, r.width() - 16.0);
                                ui.painter().galley(egui::pos2(r.left() + 8.0, shade.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
                                let badge = egui::Rect::from_min_size(r.min, vec2(34.0, 17.0));
                                ui.painter().rect_filled(badge, egui::CornerRadius { nw: t.corner_small().nw, se: 4, ne: 0, sw: 0 }, t.accent_2);
                                ui.painter().text(badge.center(), egui::Align2::CENTER_CENTER, "DLC", w::font_bold(10.5), Color32::WHITE);
                            } else {
                                w::skeleton(ui, t, r, t.corner_small());
                            }
                        }
                        let off = self.games.get(&id).is_some_and(|g| g.disabled_dlc.contains(d));
                        if off {
                            ui.painter().rect_filled(r, t.corner_small(), Color32::from_black_alpha(150));
                        }
                        if resp.on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            ctx.navigate("store", Some(format!("app:{d}")));
                        }
                    }
                });
            });
        });
        ui.add_space(16.0);
    }

    fn side_panels(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId, installed: Option<&InstalledGame>, owned: Option<&model::OwnedApp>) {
        // Notes.
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::caption_text(&t, t!("NOTES")));
            ui.add_space(4.0);
            let s = self.games.entry(id).or_default();
            ui.add(egui::TextEdit::multiline(&mut s.notes).hint_text(t!("Write a note for yourself…")).desired_rows(3).desired_width(f32::INFINITY)).with_edit_menu();
        });
        ui.add_space(12.0);

        // Friends who are playing.
        let friends = ctx.state.friends_playing(id);
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::caption_text(&t, t!("FRIENDS PLAYING NOW")));
            ui.add_space(4.0);
            if friends.is_empty() {
                ui.label(w::text(t!("None of your friends are playing this right now."), 13.0, t.text_faint));
            }
            ui.horizontal_wrapped(|ui| {
                for p in friends {
                    w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 36.0, Some(t.in_game)).on_hover_text(&p.name);
                }
            });
        });
        ui.add_space(12.0);

        // Workshop.
        if let Some(g) = installed {
            let items = local::manage::workshop_items(g);
            if !items.is_empty() {
                w::card(t).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(w::caption_text(&t, t!("STEAM WORKSHOP")));
                    ui.add_space(4.0);
                    let total: u64 = items.iter().map(|i| i.size).sum();
                    ui.label(w::text(t!("{n} items · {size}", n = items.len(), size = ui::bytes(total)), 13.5, t.text));
                    ui.horizontal(|ui| {
                        if w::button(ui, t, None, t!("Manage"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            self.props = Some(props::Props { app: id, tab: props::PropTab::Workshop, ..Default::default() });
                        }
                        if w::button(ui, t, None, t!("Browse the Workshop"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            ctx.navigate("workshop", Some(id.to_string()));
                        }
                    });
                });
                ui.add_space(12.0);
            }
        }

        // Details.
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::caption_text(&t, t!("DETAILS")));
            ui.add_space(4.0);
            egui::Grid::new("game-details").num_columns(2).spacing(vec2(14.0, 6.0)).show(ui, |ui| {
                ui.label(w::caption_text(&t, t!("APP ID")));
                ui.label(w::text(id.to_string(), 13.0, t.text));
                ui.end_row();
                if let Some(n) = self.current_players(id) {
                    ui.label(w::caption_text(&t, t!("PLAYING NOW")));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (dot, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(dot.center(), 4.0, t.play);
                        ui.label(w::text(super::store::thousands(n as u64), 13.0, t.text));
                    })
                    .response
                    .on_hover_text(t!("People playing on Steam right now. Updates every minute."));
                    ui.end_row();
                }
                if let Some(g) = installed {
                    let (build, branch) = self.cached_build(g);
                    ui.label(w::caption_text(&t, t!("BUILD")));
                    ui.label(w::text(if build == 0 { "—".to_owned() } else if branch != "public" { format!("{build} ({branch})") } else { build.to_string() }, 13.0, t.text));
                    ui.end_row();
                    ui.label(w::caption_text(&t, t!("LAST UPDATED")));
                    ui.label(w::text(g.last_updated.map(news::date).unwrap_or_else(|| "—".into()), 13.0, t.text));
                    ui.end_row();
                }
                if let Some(o) = owned {
                    if !o.branches.is_empty() {
                        ui.label(w::caption_text(&t, t!("VERSIONS")));
                        ui.label(w::text(o.branches.len().to_string(), 13.0, t.text));
                        ui.end_row();
                    }
                }
            });
        });
    }

    fn queue_install(&mut self, ctx: &mut Ctx, id: AppId, library: Option<std::path::PathBuf>) {
        self.queue_install_as(ctx, id, library, String::new(), #[cfg(all(target_os = "linux", target_arch = "aarch64"))] None, #[cfg(all(target_os = "linux", target_arch = "aarch64"))] false, #[cfg(all(target_os = "linux", target_arch = "aarch64"))] None);
    }

    /// Every desktop "Install" entry goes through this guard: a soundtrack must
    /// never enter the game install pipeline (which targets `steamapps/common`).
    fn open_install_dialog(&mut self, ctx: &mut Ctx, id: AppId) {
        if is_soundtrack_app(ctx, id) {
            ctx.toast(soundtrack_notice());
            return;
        }
        self.install_dialog = Some(InstallDialog::new(id, ctx));
    }

    /// `platform`: the build to download ("windows", "linux"; empty keeps
    /// the installed one, else Windows).
    fn queue_install_as(&mut self, ctx: &mut Ctx, id: AppId, library: Option<std::path::PathBuf>, platform: String,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] selection: Option<&install_storage::Picker>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] automatic: bool,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] estimate_review: Option<&CurrentInstallEstimate>,
    ) -> bool {
        let s = self.games.get(&id).cloned().unwrap_or_default();
        if is_soundtrack_app(ctx, id) {
            ctx.toast(soundtrack_notice());
            return false;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if ctx.state.download_held(id) || (!automatic && pending_change(ctx.state, id)) {
            ctx.toast(t!("Review the pending task in Downloads first."));
            return false;
        }
        let installed = ctx.local.games.iter().find(|g| g.app_id == id && library.as_ref().is_none_or(|root| &g.library == root));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let installed_result: Result<Option<&InstalledGame>, &'static str> = match library.as_ref() {
            Some(root) if selection.is_none() => {
                let inventory = if ctx.local.installations.iter().any(|g| g.app_id == id) {
                    &ctx.local.installations
                } else {
                    &ctx.local.games
                };
                match copy_update_plans::resolve_exact_copy(
                    inventory,
                    &ctx.local.libraries,
                    &ctx.local.incomplete_scans,
                    id,
                    root,
                    true,
                    true,
                    &|p| local::odin_storage::scanned_library(p).ok().map(copy_update_plans::volume_witness),
                ) {
                    Ok((copy, _)) => Ok(Some(copy)),
                    Err(CopyUpdateReject::IncompleteScan | CopyUpdateReject::DuplicateOrAmbiguousCopy) => {
                        Err(t!("The library changed. Review your selection and try again."))
                    }
                    Err(CopyUpdateReject::MissingMount) => Err(install_storage::message(
                        local::odin_storage::scanned_library(root)
                            .err()
                            .unwrap_or(local::odin_storage::StorageError::Unavailable),
                    )),
                    Err(CopyUpdateReject::UnsafeDirectory) => {
                        Err(install_storage::message(local::odin_storage::StorageError::UnsafeDirectory))
                    }
                    Err(_) => Err(install_storage::message(local::odin_storage::StorageError::GameMissing)),
                }
            }
            _ => Ok(installed),
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let installed = match installed_result {
            Ok(copy) => copy,
            Err(reason) => {
                if !automatic {
                    ctx.toast(reason);
                }
                return false;
            }
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let owned = ctx.state.apps.as_ref().and_then(|a| a.get(&id));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (language, branch) = game_download_preferences(&s.language, &s.branch, installed, owned);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if selection.is_some() {
            let current=self.current_install_estimate(ctx,id,&platform);
            if current.request.total.is_none() || estimate_review!=Some(&current)
                || current.request.language!=language || current.request.branch!=branch {
                ctx.toast(t!("The library changed. Review your selection and try again."));
                return false;
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if automatic {
            let next = owned.and_then(|app| client::download::auto_guard::Release::lookup(&branch, &app.branches));
            if ctx.state.held.skip_auto(id, next.as_ref()) || self.auto_queued.seen(id, &next) { return false; }
            let Some(game) = installed else { return false };
            if !s.branch.is_empty() || ctx.state.held.has_skip(id) {
                let (build, installed_branch) = local::manage::installed_build(game);
                if !s.branch.is_empty() && (build == 0 || installed_branch != s.branch) {
                    return false;
                }
                if s.branch.is_empty() && ctx.state.held.has_skip(id) && (build == 0 || branch != installed_branch) {
                    return false;
                }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (library, target) = {
            use client::download::odin::Target;
            use local::odin_storage::StorageError;
            let attempt = || -> Result<_, &'static str> {
                let path = library.as_ref().ok_or_else(|| install_storage::message(StorageError::GameMissing))?;
                let target = if let Some(picker) = selection {
                    if ctx.local.games.iter().any(|g| g.app_id == id) || self.is_app_busy(ctx, id) {
                        return Err(t!("The game or its installation has changed. Return to the game and try again."));
                    }
                    let (confirmed, _) = picker.checked(path)?;
                    let app = ctx.state.apps.as_ref().and_then(|apps| apps.get(&id)).ok_or_else(|| t!("The selected storage device is unavailable."))?;
                    let target = Target::new(confirmed.clone(), app).map_err(install_storage::message)?;
                    if !ctx.local.libraries.contains(path) {
                        local::remember_install_location(confirmed).map_err(install_storage::message)?;
                    }
                    Ok(target)
                } else {
                    let game = installed.ok_or_else(|| install_storage::message(StorageError::GameMissing))?;
                    Target::update(game)
                };
                Ok((path.clone(), target.map_err(install_storage::message)?))
            };
            match attempt() {
                Ok(value) => value,
                Err(reason) => {
                    if !automatic {
                        ctx.toast(reason);
                    }
                    return false;
                }
            }
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let library = library.or_else(|| installed.map(|g| g.library.clone())).or_else(|| ctx.local.libraries.first().cloned()).unwrap_or_else(|| ctx.local.steam_root.clone());
        let steam_root = if ctx.local.steam_root.as_os_str().is_empty() { library.clone() } else { ctx.local.steam_root.clone() };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let owned = ctx.state.apps.as_ref().and_then(|a| a.get(&id));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let (language, branch) = game_download_preferences(&s.language, &s.branch, installed, owned);
        let request = client::download::InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: Some(target),
            app_id: id,
            library,
            steam_root,
            branch,
            language,
            skip_dlc: s.disabled_dlc.iter().copied().collect(),
            add_dlc: s.enabled_dlc.iter().copied().collect(),
            platform,
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if automatic {
            // The UI-owned policy is the last to publish before the command.
            // The actor holds this exact grant again through its first pin.
            let Some(flags) = self.flags.as_ref().and_then(|f| f.lock().ok().map(|f| *f)) else { return false; };
            let Some(rules) = self.auto_update_rules(ctx.state, flags) else { return false; };
            if !Self::automatic_update_admitted(rules.gate, s.auto_update, rules.inherited) { return false; }
            let release = owned.and_then(|app| client::download::auto_guard::Release::lookup(&request.branch, &app.branches));
            let prepare = if let Some(range) = rules.window {
                let (hm, seconds) = crate::bigpicture::system::local_clock_hm();
                if !super::downloads::admits_update(Some(range), &hm) {
                    if release.is_none() || super::downloads::next_update_check(range, &hm, seconds).is_none() { return false; }
                    // Scheduling an update must never implicitly schedule a beta switch.
                    let Some(copy) = installed else { return false; };
                    let (build, branch) = local::manage::installed_build(copy);
                    if build == 0 || branch != request.branch || ctx.local.incomplete_scans.contains(&copy.library) { return false; }
                    Some(client::download::ScheduleWindow::from_hours(range.0, range.1))
                } else { None }
            } else { None };
            let Some(intent) = self.auto_queued.publish(rules.owner, rules.epoch, id, release) else { return false; };
            let intent = if let Some(window) = prepare { intent.for_window(window) } else { intent };
            ctx.send(Command::AutoInstall(request, intent));
            return true;
        }
        ctx.send(Command::Install(request));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        ctx.toast(t!("Download requested"));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        ctx.toast(t!("Added to downloads"));
        true
    }

    fn add_shortcut(&mut self, ctx: &mut Ctx, id: AppId, g: &InstalledGame) {
        if is_soundtrack_app(ctx, id) {
            ctx.toast(soundtrack_notice());
            return;
        }
        let owned = ctx.state.apps.as_ref().and_then(|a| a.get(&id));
        match crate::links::desktop_shortcut(id, &g.name, crate::links::game_icon(owned, &g.install_dir)) {
            Ok(_) => ctx.toast(t!("Shortcut added to your desktop")),
            Err(e) => {
                tracing::warn!(app_id = id, error = %e, "Failed to create desktop shortcut");
                ctx.toast(format_generic_io_error(&e));
            }
        }
    }

    fn install_window(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        if self.install_dialog.as_ref().is_some_and(|dlg| is_soundtrack_app(ctx, dlg.app)) {
            self.install_dialog = None;
            ctx.toast(soundtrack_notice());
            return;
        }
        let account = self.account;
        let Some(dlg) = &mut self.install_dialog else { return };
        let id = dlg.app;
        let settings = self.games.get(&id).cloned().unwrap_or_default();
        let name = ctx.state.app_name(id).unwrap_or_default().to_string();
        let mut go = false;
        let mut close = false;
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let mut shown_estimate = CurrentInstallEstimate::default();
        ui::widgets::modal(ui.ctx(), egui::Id::unique(("install", id))).show(ui.ctx(), |ui| {
            ui.set_width(520.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(150.0, 70.0), Sense::hover());
                w::image_or_skeleton(ui, t, r, &art::header(id), t.corner_small());
                ui.vertical(|ui| {
                    ui.label(w::text(t!("Install"), 13.0, t.text_dim));
                    ui.label(w::text_bold(&name, 20.0, t.text));
                });
            });
            ui.add_space(12.0);
            ui.label(w::text_medium(t!("Install to"), 12.5, t.text_dim));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let again = w::button(ui, t, Some(icons::DRIVES), t!("Recheck storage"), w::Kind::Ghost, w::Size::Sm).clicked();
                dlg.picker.refresh(ui, ctx.state.steam_id, &ctx.local.steam_root, &ctx.local.libraries, &mut dlg.library, again);
                let rows = dlg.picker.rows.clone();
                if let Some(rows) = rows.get() {
                    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                        for (path, probe) in rows {
                            let folder = install_storage::destination(path, &ctx.local.steam_root, probe);
                            let label = format!("{folder}   ·   {}", install_storage::label(probe));
                            if ui.radio(dlg.picker.marks_selected(&dlg.library, path, probe), label).clicked() {
                                dlg.picker.select(&mut dlg.library, path, probe);
                            }
                        }
                    });
                }
                if w::button(ui, t, Some(icons::FOLDER), t!("Choose another folder…"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        // Only accept an existing library. Registration is deferred until Install.
                        match local::odin_storage::preview(&path, None) {
                            Ok((id, space)) => {
                                dlg.picker.select(&mut dlg.library, &path, &Ok((id, space)));
                                dlg.picker.restart(ui, &dlg.library);
                            }
                            Err(error) => ctx.toast(install_storage::message(error)),
                        }
                    }
                }
                if let Err(reason) = dlg.picker.checked(&dlg.library) {
                    ui.label(w::text(reason, 13.0, t.text_dim));
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            for lib in &dlg.libraries {
                let free = fs4_free(lib);
                let label = format!("{}   ·   {}", lib.display(), t!("{size} free", size = free.map(ui::bytes).unwrap_or_else(|| "?".into())));
                w::radio_value(ui, t, &mut dlg.library, lib.clone(), w::text(label, 13.5, t.text));
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if w::button(ui, t, Some(icons::FOLDER), t!("Choose another folder…"), w::Kind::Ghost, w::Size::Sm).clicked() {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    // Remembered, so games installed there show up (with or
                    // without a Steam install).
                    if let Err(e) = local::add_library(&p) {
                        tracing::warn!(path = %p.display(), error = %e, "Failed to add library folder");
                        ctx.toast(format_generic_io_error(&e.to_string()));
                    }
                    dlg.libraries.push(p.clone());
                    dlg.library = p;
                }
            }
            if dlg.choose_platform {
                ui.add_space(8.0);
                ui.label(w::text_medium(t!("Version"), 12.5, t.text_dim));
                w::radio_value(ui, t, &mut dlg.platform, "windows".to_string(), w::text(t!("Windows (runs with Proton)"), 13.5, t.text));
                w::radio_value(ui, t, &mut dlg.platform, "linux".to_string(), w::text(t!("Linux (native)"), 13.5, t.text));
                if dlg.platform == "linux" {
                    ui.label(w::text(t!("Aurora's own Steam features work in the Windows version. The Linux version gets them from your Steam install."), 12.5, t.text_dim));
                }
            }
            ui.add_space(8.0);
            let current_estimate = dlg.size(ctx, account, &settings);
            let estimate = current_estimate.bytes();
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            { shown_estimate=current_estimate; }
            if let Some(size) = estimate.total.filter(|&size| size > 0) {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                ui.label(w::text(format!("{}   {}", t!("Estimated size"), ui::bytes(size)), 13.5, t.text));
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                ui.label(w::text(t!("Space required: {size}", size = ui::bytes(size)), 13.5, t.text));
            } else {
                ui.label(w::text(format!("{}   {}", t!("Estimated size"), t!("Unknown")), 13.5, t.text_dim));
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if estimate.lower_bound > 0 && fs4_free(&dlg.library).is_some_and(|free| free < estimate.lower_bound) {
                ui.label(w::text(format!("{}  {}", icons::WARNING, t!("Not enough free space on this drive.")), 13.0, t.danger));
            }
            ui.add_space(6.0);
            w::check(ui, t, &mut dlg.desktop, t!("Create a desktop shortcut"));
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                ui.add_enabled_ui(estimate.total.is_some() && dlg.picker.checked(&dlg.library).is_ok(), |ui| {
                    go = w::button(ui, t, Some(icons::DOWNLOAD), t!("Install"), w::Kind::Primary, w::Size::Md).clicked();
                });
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                if w::button(ui, t, Some(icons::DOWNLOAD), t!("Install"), w::Kind::Primary, w::Size::Md).clicked() {
                    go = true;
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if go {
            let mut d = self.install_dialog.take().unwrap();
            let current_revision = ctx.state.download_consent_revision();
            if d.consent_revision != current_revision {
                // This click did not authorize the changed queue/Verify/login
                // scope. Refresh the review, but don't send a download command.
                d.consent_revision = current_revision;
                d.picker.refresh(ui, ctx.state.steam_id, &ctx.local.steam_root, &ctx.local.libraries, &mut d.library, true);
                self.install_dialog = Some(d);
                ctx.toast(t!("The library changed. Review your selection and try again."));
                return;
            }
            if !self.install_selected(ctx, id, d.library.clone(), d.desktop, &d.platform, &d.picker, &shown_estimate) {
                d.picker.refresh(ui, ctx.state.steam_id, &ctx.local.steam_root, &ctx.local.libraries, &mut d.library, true);
                self.install_dialog = Some(d);
            }
        } else if close {
            self.install_dialog = None;
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if go {
            let d = self.install_dialog.take().unwrap();
            if d.desktop {
                self.shortcut_after_install.insert(id, d.library.clone());
            }
            self.queue_install_as(ctx, id, Some(d.library), d.platform);
        } else if close {
            self.install_dialog = None;
        }
    }

    fn start_verify(&mut self, ctx: &mut Ctx, g: &InstalledGame) {
        if is_soundtrack_app(ctx, g.app_id) {
            ctx.toast(soundtrack_notice());
            return;
        }
        if self.is_app_busy(ctx, g.app_id) {
            ctx.toast(t!("Busy"));
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.send_native_integrity_verify(ctx, g, None) { return; }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        ctx.send(Command::VerifyGame { game: g.clone(), steam_root: ctx.local.steam_root.clone() });
        ctx.navigate("downloads", None);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn odin_verify_ui_outcome(report: &VerifyReport, applies_to_installation: bool) -> local::odin_verify::Outcome {
        use local::odin_verify::{Outcome, classify};
        if !report.cancelled && !applies_to_installation { Outcome::Incomplete } else { classify(report) }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn invalidate_qa_check(&mut self, id: AppId) {
        self.qa_verify_request.invalidate(id, &mut self.reports);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn arm_qa_check(&mut self, ctx: &Ctx, game: &InstalledGame, pass: Option<u64>) -> Option<client::VerifyQaRequest> {
        let scope = QaVerifyCopy::current(self.account, ctx, game)?;
        let request = client::session::qa_verify::activated(game.app_id, self.qa_verify_epoch?, pass?)?;
        self.qa_verify_request.start(request, scope);
        Some(request)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn qa_checked_seq(&mut self, ctx: &Ctx, id: AppId, selected: Option<&InstalledGame>) -> Option<client::VerifyQaRequest> {
        if id != 3029110 { return None; }
        if self.qa_verify_request.0.is_none()
            && !self.reports.get(&id).is_some_and(|r| r.qa_check.is_some()) { return None; }
        let current = selected.and_then(|g| QaVerifyCopy::current(self.account, ctx, g));
        if self.qa_verify_request.0.as_ref().is_some_and(|(token,bound)|
            current.as_ref() != Some(bound) || !self.qa_verify_epoch.is_some_and(|e| token.belongs_to(e))
                || !client::session::qa_verify::current(*token)) {
            self.qa_verify_request.retire();
        }
        let r = self.reports.get_mut(&id)?;
        if let Some((owner, token)) = &r.qa_check && current.as_ref() == Some(owner)
            && self.qa_verify_epoch.is_some_and(|e| token.belongs_to(e))
            && client::session::qa_verify::current(*token)
            && selected.is_some_and(|g| r.report.applies_to(g)) { return Some(*token); }
        r.qa_check = None;
        None
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn verify_finished(&mut self, ctx: &mut Ctx, id: AppId, result: &Result<VerifyReport, String>,
        qa_request: Option<client::VerifyQaRequest>) {
        use local::odin_verify::Outcome;
        let current_request = qa_request.filter(|r| self.qa_verify_epoch.is_some_and(|e| r.belongs_to(e))
            && client::session::qa_verify::current(*r));
        let armed = if id == 3029110 { self.qa_verify_request.consume(current_request) } else { None };

        // A receipt must never choose a repair destination after a rescan.
        self.reports.remove(&id);
        let report = match result {
            Ok(r) => r,
            Err(e) => {
                // The QA observation reports only the error class/counts, not
                // the diagnostic body (which can contain a user's paths).
                if !client::session::qa_verify::enabled() {
                    tracing::warn!(app_id = id, error = %e, "Game verification failed");
                }
                ctx.toast(format_generic_io_error(e));
                let _ = client::session::qa_verify::ui_observed(id, qa_request, result, None, false, false);
                return;
            }
        };
        let name = ctx.state.app_name(id).map(String::from)
            .or_else(|| ctx.local.games.iter().find(|g| g.app_id == id).map(|g| g.name.clone()))
            .unwrap_or_else(|| id.to_string());
        let applies = report.cancelled || ctx.local.installations.iter().any(|g| g.app_id == id && report.applies_to(g));
        let outcome = Self::odin_verify_ui_outcome(report, applies);
        let message = match outcome {
            Outcome::Cancelled => t!("{name}: verification cancelled.", name = name),
            Outcome::Incomplete => t!("Verification of {name} was incomplete. Check the storage device and file lists, then retry.", name = name),
            Outcome::Passed => t!("{name}: all {n} files are OK.", name = name, n = report.ok),
            Outcome::NeedsReview(n) => t!("Could not verify {n} files for {name}. Check the installation folder before updating.", n = n, name = name),
        };
        ctx.toast(message);
        let applied = if matches!(outcome, Outcome::Passed | Outcome::NeedsReview(_)) {
            self.reports.insert(id, AppliedReport { report: report.clone(), qa_check: None });
            true
        } else { false };
        let scope_matches = armed.as_ref().is_some_and(|bound| ctx.local.installations.iter().any(|g| g.app_id == id
            && QaVerifyCopy::current(self.account, ctx, g).as_ref() == Some(bound) && report.applies_to(g)));
        let seq = client::session::qa_verify::ui_observed(id, qa_request, result, Some(outcome), applied, scope_matches);
        if let (Some(seq), Some(bound)) = (seq, armed)
            && let Some(row) = self.reports.get_mut(&id) {
            row.qa_check = Some((bound, seq));
        }
    }

    /// Like Steam: report the check, and download damaged or missing files again.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    fn verify_finished(&mut self, ctx: &mut Ctx, id: AppId, result: &Result<local::manage::VerifyReport, String>) {
        let name = ctx.state.app_name(id).map(String::from).or_else(|| ctx.local.games.iter().find(|g| g.app_id == id).map(|g| g.name.clone())).unwrap_or_default();
        let report = match result {
            Ok(r) => r.clone(),
            Err(e) => {
                tracing::warn!(app_id = id, error = %e, "Game verification failed");
                ctx.toast(format_generic_io_error(e));
                return;
            }
        };
        if report.cancelled {
            ctx.toast(t!("{name}: verification cancelled.", name = name));
        } else if !report.unchecked_depots.is_empty() && report.files == 0 {
            ctx.toast(t!("{name}: Steam's file list for this game isn't on this PC, so it can't be checked yet.", name = name));
        } else if report.healthy() {
            ctx.toast(t!("{name}: all {n} files are OK.", name = name, n = report.ok));
        } else {
            let bad = report.missing.len() + report.corrupt.len();
            ctx.toast(t!("{name}: {n} files failed to validate and will be downloaded again.", name = name, n = bad));
            if let Some(g) = ctx.local.games.iter().find(|g| g.app_id == id).cloned() {
                self.queue_install(ctx, id, Some(g.library.clone()));
            }
        }
        self.reports.insert(id, report);
    }

    fn news_feed_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let mut local_recent: Vec<(u64, AppId)> = crate::offline_ui::personal_games(ctx.state, ctx.local)
            .iter()
            .filter_map(|g| g.last_played.map(|lp| (lp, g.app_id)))
            .collect();
        local_recent.sort_by_key(|(lp, _)| std::cmp::Reverse(*lp));
        let mut ids: Vec<AppId> = local_recent.into_iter().map(|(_, id)| id).collect();
        if let Some(Ok(pg)) = ctx.state.player_games.get(&ctx.state.steam_id) {
            let mut owned_recent: Vec<_> = pg.iter().collect();
            owned_recent.sort_by_key(|g| std::cmp::Reverse(g.last_played));
            for g in owned_recent {
                if !ids.contains(&g.app_id) {
                    ids.push(g.app_id);
                }
            }
        }
        for g in &ctx.local.games {
            if !ids.contains(&g.app_id) {
                ids.push(g.app_id);
            }
        }
        ids.truncate(15);
        let (posts, loading) = self.whats_new_posts_with_limit(
            &ids,
            whats_new::DEFAULT_PER_APP,
            whats_new::DEFAULT_MAX_AGE_SECS,
        );

        egui::ScrollArea::vertical().id_salt("lib-news-feed").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(22.0);
            w::centered(ui, 980.0, 28.0, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(w::caption_text(t, t!("LIBRARY")));
                        ui.label(w::text_bold(t!("Update News"), 24.0, t.text));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::button(ui, t, Some(icons::BACK), t!("Back to Library"), w::Kind::Secondary, w::Size::Md).clicked() {
                            self.return_home();
                        }
                    });
                });
                ui.add_space(16.0);
                if posts.is_empty() && loading {
                    for _ in 0..4 {
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 130.0), Sense::hover());
                        w::skeleton(ui, t, r, t.corner());
                        ui.add_space(10.0);
                    }
                    return;
                }
                if posts.is_empty() {
                    w::empty(ui, t, icons::NOTE, t!("No recent updates"), t!("Updates and announcements from your games will appear here."));
                    return;
                }
                for (app_id, idx, ev) in posts {
                    let game_name = ctx
                        .state
                        .app_name(app_id)
                        .map(String::from)
                        .or_else(|| ctx.local.games.iter().find(|g| g.app_id == app_id).map(|g| g.name.clone()))
                        .unwrap_or_else(|| app_id.to_string());
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 144.0), Sense::click());
                    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                    ui.painter().rect_filled(rect, t.corner(), w::mix(t.surface, t.surface_hover, hover));
                    ui.painter().rect_stroke(rect, t.corner(), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
                    let img = Rect::from_min_size(rect.min + vec2(12.0, 12.0), vec2(214.0, 120.0));
                    let art_url = ev.capsule.as_deref().or(ev.header.as_deref());
                    match art_url {
                        Some(u) => w::image_or_skeleton(ui, t, img, u, t.corner_small()),
                        None => {
                            let hdr = art::header(app_id);
                            w::image_or_skeleton(ui, t, img, &hdr, t.corner_small());
                        }
                    }
                    let text_rect = Rect::from_min_max(pos2(img.right() + 16.0, rect.top() + 12.0), rect.max - vec2(14.0, 12.0));
                    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(Layout::top_down(Align::Min)));
                    c.horizontal(|ui| {
                        ui.label(w::text_bold(i18n::tr_dyn(ev.kind.label()).to_uppercase(), 11.0, news::kind_color(t, ev.kind)));
                        ui.label(w::text("·", 11.0, t.text_faint));
                        ui.label(w::text_medium(&game_name, 12.0, t.accent));
                        ui.label(w::text("·", 11.0, t.text_faint));
                        ui.label(w::text(news::date(ev.time), 11.5, t.text_faint));
                    });
                    c.add(egui::Label::new(w::text_bold(&ev.title, 16.5, t.text)).truncate());
                    c.add_space(4.0);
                    let summary: String = ev.summary.chars().take(220).collect();
                    c.add(egui::Label::new(w::text(summary, 13.0, t.text_dim)).wrap());
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.reader = Some(Reader { app: app_id, index: idx });
                    }
                    ui.add_space(12.0);
                }
            });
        });
    }

    fn hidden_games_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let rows: Vec<(AppId, String, Option<String>, Option<InstalledGame>)> = entries(ctx.state, ctx.local)
            .into_iter()
            .filter(|e| self.hidden.contains(&e.app_id))
            .map(|e| {
                let icon = e.owned.and_then(|o| o.icon.as_deref()).map(|h| art::icon(e.app_id, h));
                (e.app_id, e.name.to_owned(), icon, e.installed.cloned())
            })
            .collect();
        egui::ScrollArea::vertical().id_salt("lib-hidden").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(22.0);
            w::centered(ui, 980.0, 28.0, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(w::caption_text(t, t!("LIBRARY")));
                        ui.label(w::text_bold(t!("Hidden Games"), 24.0, t.text));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::button(ui, t, Some(icons::BACK), t!("Show all games"), w::Kind::Secondary, w::Size::Md).clicked() {
                            self.return_home();
                        }
                    });
                });
                ui.add_space(16.0);
                if rows.is_empty() {
                    w::empty(ui, t, icons::EYE_SLASH, t!("No hidden games"), t!("Right-click any game in your library and choose “Hide this game” to hide it here."));
                    return;
                }
                for (id, name, icon_url, installed) in rows {
                    let playing = ctx.state.playing == Some(id);
                    egui::Frame::new()
                        .fill(t.surface)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (ir, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                                let hdr = art::header(id);
                                let urls: Vec<&str> = icon_url.as_deref().into_iter().chain([hdr.as_str()]).collect();
                                if !w::paint_cover_first(ui, ir, &urls, CornerRadius::same(4)) {
                                    ui.painter().rect_filled(ir, CornerRadius::same(4), t.raised);
                                }
                                ui.add_space(8.0);
                                ui.vertical(|ui| {
                                    ui.label(w::text_semibold(&name, 14.5, t.text));
                                    let sub = if playing {
                                        t!("Running").to_string()
                                    } else if installed.is_some() {
                                        t!("Installed").to_string()
                                    } else {
                                        t!("Not installed").to_string()
                                    };
                                    ui.label(w::text(sub, 12.0, t.text_dim));
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if w::button(ui, t, Some(icons::EYE), t!("Unhide"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                        if self.hidden.remove(&id) {
                                            self.bump_collections_rev();
                                        }
                                    }
                                    if w::button(ui, t, None, t!("Open"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                        self.selected = Some(id);
                                    }
                                    if let Some(g) = &installed {
                                        if !playing && w::button(ui, t, Some(icons::PLAY), t!("Play"), w::Kind::Play, w::Size::Sm).clicked() {
                                            let args = self.launch_args_for(id);
                                            self.launch_or_notice(ctx, id, g.install_dir.clone(), args);
                                        }
                                    } else if w::button(ui, t, Some(icons::DOWNLOAD), t!("Install"), w::Kind::Primary, w::Size::Sm).clicked() {
                                        self.open_install_dialog(ctx, id);
                                    }
                                });
                            });
                        });
                    ui.add_space(8.0);
                }
            });
        });
    }

    fn soundtracks_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let reason = soundtrack_notice();
        let mut rows: Vec<(AppId, String, Option<String>, Option<InstalledGame>)> = entries(ctx.state, ctx.local)
            .into_iter()
            .filter_map(|e| {
                if !is_soundtrack_app(ctx, e.app_id) {
                    return None;
                }
                let icon = e.owned.and_then(|o| o.icon.as_deref()).map(|h| art::icon(e.app_id, h));
                // Only a real content directory under `steamapps/music` counts
                // as downloaded; a manifest alone must not prompt a re-download,
                // and a same-named game folder under `common` is not audio.
                let installed = super::music_copy(ctx.state, ctx.local, e.app_id);
                Some((e.app_id, e.name.to_owned(), icon, installed))
            })
            .collect();
        rows.sort_by(|a, b| model::cmp_ignore_case(&a.1, &b.1));
        let downloaded: Vec<&InstalledGame> = rows.iter().filter_map(|r| r.3.as_ref()).collect();
        let downloaded_bytes: u64 = downloaded.iter().map(|g| g.size_on_disk).sum();
        let title = format!("{} ({})", t!("Soundtracks"), rows.len());
        let summary = (!downloaded.is_empty()).then(|| {
            t!("{n} soundtracks · {size}", n = downloaded.len(), size = ui::bytes(downloaded_bytes))
        });
        egui::ScrollArea::vertical().id_salt("lib-soundtracks").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(22.0);
            w::centered(ui, 980.0, 28.0, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(w::caption_text(t, t!("LIBRARY")));
                        ui.label(w::text_bold(title, 24.0, t.text));
                        if let Some(summary) = &summary {
                            ui.label(w::text(summary.clone(), 12.5, t.text_dim));
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::button(ui, t, Some(icons::BACK), t!("Show all games"), w::Kind::Secondary, w::Size::Md).clicked() {
                            self.return_home();
                        }
                    });
                });
                ui.add_space(16.0);
                if rows.is_empty() {
                    w::empty(ui, t, icons::SPEAKER_HIGH, t!("No soundtracks"), t!("Soundtracks you own on Steam appear here."));
                    return;
                }
                for (id, name, icon_url, installed) in rows {
                    egui::Frame::new()
                        .fill(t.surface)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (ir, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                                let hdr = art::header(id);
                                let urls: Vec<&str> = icon_url.as_deref().into_iter().chain([hdr.as_str()]).collect();
                                if !w::paint_cover_first(ui, ir, &urls, CornerRadius::same(4)) {
                                    ui.painter().rect_filled(ir, CornerRadius::same(4), t.raised);
                                }
                                ui.add_space(8.0);
                                ui.vertical(|ui| {
                                    ui.label(w::text_semibold(&name, 14.5, t.text));
                                    ui.label(w::text(if installed.is_some() { t!("Downloaded") } else { t!("Not downloaded") }, 12.0, t.text_dim));
                                    if installed.is_none() {
                                        ui.label(w::text(reason.clone(), 11.0, t.text_faint));
                                    }
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if w::button(ui, t, None, t!("Open"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                        self.selected = Some(id);
                                    }
                                    if let Some(g) = &installed {
                                        if w::button(ui, t, Some(icons::FOLDER), t!("Browse files"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                            local::open_folder(&g.install_dir);
                                        }
                                    } else {
                                        ui.add_enabled_ui(false, |ui| {
                                            w::button(ui, t, Some(icons::DOWNLOAD), t!("Download"), w::Kind::Primary, w::Size::Sm)
                                        }).inner.on_hover_text(reason.clone());
                                    }
                                });
                            });
                        });
                    ui.add_space(8.0);
                }
            });
        });
    }

    /// Compact single-column game list for `View -> Small Mode`.
    pub(crate) fn show_small_mode(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        self.finish_uninstalls(ctx);
        self.downloading = ctx
            .state
            .downloads
            .values()
            .filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
            .map(|d| (d.app_id, d.paused))
            .collect();
        self.queued = ctx.state.download_queue.iter().copied().collect();

        ui.add_space(4.0);
        let width = ui.available_width();
        w::search(ui, t, &mut self.search, t!("Search games"), width);
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
            for (f, label) in [(Filter::All, t!("All")), (Filter::Installed, t!("Installed")), (Filter::Favorites, icons::STAR)] {
                if w::chip(ui, t, label, self.filter == f).clicked() {
                    self.filter = f;
                }
            }
            if !self.hidden.is_empty() && w::chip(ui, t, icons::EYE, self.show_hidden).on_hover_text(t!("Show hidden games")).clicked() {
                self.show_hidden = !self.show_hidden;
            }
        });
        ui.add_space(6.0);

        let rows: Vec<(AppId, String, Option<String>, Option<InstalledGame>, bool)> = self
            .filtered(ctx)
            .into_iter()
            .map(|e| {
                let icon = e.owned.and_then(|o| o.icon.as_deref()).map(|h| art::icon(e.app_id, h));
                (e.app_id, e.name.to_owned(), icon, e.installed.cloned(), e.owned.is_some())
            })
            .collect();

        egui::ScrollArea::vertical().id_salt("lib-small-mode").auto_shrink([false, false]).show(ui, |ui| {
            if rows.is_empty() {
                ui.add_space(16.0);
                ui.label(w::text(t!("No matching games."), 13.0, t.text_faint));
            }
            for (id, name, icon_url, installed, owned) in rows {
                let playing = ctx.state.playing == Some(id);
                let stop_offer = if playing { LibraryStop::offered(ctx.state, id) } else { None };
                let size = vec2(ui.available_width() - 4.0, 32.0);
                let (rect, resp) = if client::STANDALONE_ARM && ctx.state.account != "demo" {
                    // Do not release a Stop gesture into Play/Install when a
                    // running row changes action, or onto a recycled row.
                    let (_, rect) = ui.allocate_space(size);
                    (rect, ui.interact(rect, ui.scope_id().with(("library-compact", id, playing)), Sense::click()))
                } else {
                    ui.allocate_exact_size(size, Sense::click())
                };
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let sel = self.selected == Some(id);
                let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
                if sel {
                    ui.painter().rect_filled(rect, t.corner_small(), t.accent.gamma_multiply(0.18));
                } else if hover > 0.0 {
                    ui.painter().rect_filled(rect, t.corner_small(), w::mix(Color32::TRANSPARENT, t.surface, hover));
                }
                let icon = Rect::from_min_size(rect.min + vec2(6.0, 5.0), vec2(22.0, 22.0));
                let header = art::header(id);
                let urls: Vec<&str> = icon_url.as_deref().into_iter().chain([header.as_str()]).collect();
                if !w::paint_cover_first(ui, icon, &urls, CornerRadius::same(4)) {
                    ui.painter().rect_filled(icon, CornerRadius::same(4), t.surface_hover);
                }
                let setup = setup_state(ctx, id, installed.is_some());
                let busy = matches!(setup, Setup::Downloading(_) | Setup::Queued);
                let color = if busy {
                    t.accent
                } else if sel {
                    t.text
                } else if installed.is_some() {
                    w::mix(t.text_dim, t.text, hover)
                } else {
                    t.text_faint
                };
                let right_pad = if playing || busy { 56.0 } else { 20.0 };
                let mut job = egui::text::LayoutJob::simple_singleline(name.clone(), w::font_medium(13.0), color);
                job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - 40.0 - right_pad).max(40.0));
                let galley = ui.painter().layout_job(job);
                ui.painter().galley(pos2(icon.right() + 8.0, rect.center().y - galley.size().y / 2.0), galley, color);
                if playing {
                    ui.painter().text(rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, t!("Running"), w::font(11.0), t.in_game);
                } else if let Setup::Downloading(d) = &setup {
                    ui.painter().text(rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, format!("{}%", (d.fraction() * 100.0) as u32), w::font(11.0), t.accent);
                }
                self.game_menu(t, ctx, &resp, id, installed.is_some(), playing);
                if playing {
                    if let Some(command) = activate_library_stop(ui, &resp, stop_offer, true)
                        .and_then(|original| original.command(ctx.state))
                    {
                        ctx.send(command);
                    } else if resp.clicked() && !resp.double_clicked() {
                        self.selected = Some(id);
                    }
                } else if resp.double_clicked() {
                    if let Some(g) = &installed {
                        let args = self.launch_args_for(id);
                        self.launch_or_notice(ctx, id, g.install_dir.clone(), args);
                    } else if owned {
                        self.open_install_dialog(ctx, id);
                    }
                } else if resp.clicked() {
                    self.selected = Some(id);
                }
            }
        });

        self.add_dialog(ui, t, ctx);
        self.import_dialog(ui, t, ctx);
        self.reader(ui, t, ctx);
        self.install_window(ui, t, ctx);
        self.properties_window(ui, t, ctx);
        self.run_pending(ctx);
        self.naming_dialog(ui, t);
        if let Some(mut dlg) = self.storage_dialog.take()
            && dlg.show(ui, t, ctx, "library")
        {
            self.storage_dialog = Some(dlg);
        }
        if let Some((id, act)) = self.menu_request.take() {
            self.apply_menu(ctx, id, act);
        }
    }

    /// Home applies its recency window regardless of candidate count.
    pub(crate) fn home_whats_new_posts(&mut self, ids:&[AppId])->(Vec<(AppId,usize,store::events::GameEvent)>,bool){
        self.whats_new_posts_with_limit(ids,whats_new::DEFAULT_PER_APP,whats_new::DEFAULT_MAX_AGE_SECS)
    }
    pub(crate) fn selected_home_news_posts(&mut self, ids: &[AppId], updates_only: bool)
        -> (Vec<(AppId, usize, store::events::GameEvent)>, bool)
    {
        self.selected_news_posts_with_limit(ids, whats_new::DEFAULT_PER_APP, whats_new::DEFAULT_MAX_AGE_SECS, updates_only)
    }
    pub(crate) fn whats_new_posts(&mut self, ids:&[AppId])->(Vec<(AppId,usize,store::events::GameEvent)>,bool){
        self.home_whats_new_posts(ids)
    }

    /// Official news posts for a single game's Detail page (no 45-day age cutoff).
    pub(crate) fn detail_news_posts(&mut self, id: AppId) -> (Vec<(AppId, usize, store::events::GameEvent)>, bool) {
        self.whats_new_posts_with_limit(&[id], whats_new::DEFAULT_PER_APP, 0)
    }

    fn whats_new_posts_with_limit(
        &mut self,
        ids: &[AppId],
        per_app: usize,
        max_age_secs: u64,
    ) -> (Vec<(AppId, usize, store::events::GameEvent)>, bool) {
        self.selected_news_posts_with_limit(ids, per_app, max_age_secs, false)
    }

    fn selected_news_posts_with_limit(
        &mut self, ids: &[AppId], per_app: usize, max_age_secs: u64, updates_only: bool,
    ) -> (Vec<(AppId, usize, store::events::GameEvent)>, bool) {
        let unique_ids = whats_new::candidate_apps(
            ids.iter().copied(),
            std::iter::empty(),
            whats_new::DEFAULT_MAX_APPS,
        );
        let active_locale = i18n::language().steam_name();
        let mut batches = Vec::with_capacity(unique_ids.len());
        let mut loading = false;
        for id in unique_ids {
            match self.events(id) {
                Some(list) => batches.push((id, self.news_language, list)),
                None => loading = true,
            }
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let posts = if updates_only {
            whats_new::merge_selected_events(&batches, active_locale, now, per_app, max_age_secs, true)
        } else {
            whats_new::merge_localized_events(&batches, active_locale, now, per_app, max_age_secs)
        };
        (posts, loading)
    }

    /// What the game's main button does right now (the library page and Big
    /// Picture show the same thing).
    pub(crate) fn main_action(&mut self, ctx: &Ctx, id: AppId) -> MainAction {
        self.action_for_copy(ctx, id, ctx.local.games.iter().find(|g| g.app_id == id))
    }

    pub(crate) fn action_for_copy(&mut self, ctx: &Ctx, id: AppId, copy: Option<&InstalledGame>) -> MainAction {
        let uninstalling=self.uninstalling.contains_key(&id);
        // Original click/detail paths still make their live build/copy checks.
        copy_action_projection(ctx.state,id,copy,||is_soundtrack_app(ctx,id),uninstalling,
            |game|self.needs_update(ctx,game))
    }

    pub(crate) fn retire_ready_build_reads(&mut self){self.ready_builds.retire();}

    pub(crate) fn ready_apps_for_copies(
        &mut self,ctx:&Ctx,owner:SteamId,login:u64,local_rev:u64,copies:&[&InstalledGame],ready_folders:bool,
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        expected:&HashMap<&std::path::Path,Option<&local::odin_storage::LibraryId>>,
    )->BTreeSet<AppId>{
        if owner==0||login==0||self.account!=Some(owner)||ctx.state.steam_id!=owner
            ||ctx.state.launch_epoch!=login||ctx.state.account=="demo"||!ctx.state.online()
            ||client::family::viewer(ctx.state)!=Some(owner){
            self.ready_builds.retire();return Default::default();
        }
        // Only candidates whose actual common CTA has no non-build obstacle;
        // no pending/update/running status is granted a speculative build read.
        let candidates:Vec<_>=copies.iter().copied().filter(|copy|{
            copy.state==model::InstallState::Installed && copy_action_projection(ctx.state,copy.app_id,Some(copy),
                ||false,self.uninstalling.contains_key(&copy.app_id),|_|false)==MainAction::Play
        }).collect();
        self.ready_builds.reconcile((owner,login),local_rev,&candidates,ready_folders,|root|{
            let current=ready_build_reads::current_volume(root)?;
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            if ready_folders&&expected.get(root).copied().flatten()!=Some(&current){return None;}
            Some(current)
        });
        self.ready_builds.poll(std::time::Instant::now);
        let now=std::time::Instant::now();
        if !ready_folders{return Default::default();}
        if let (Some(rt),Some(ui))=(self.rt.clone(),self.egui.clone()){
            self.ready_builds.start(&candidates,now,move|request|{
                rt.spawn_blocking(move||request.run(ready_build_reads::read_build,std::time::Instant::now,||ui.request_repaint()));
            });
        }
        if let Some(ui)=&self.egui{
            if let Some(delay)=self.ready_builds.repaint_after(now){ui.request_repaint_after(delay);}
        }
        candidates.into_iter().filter_map(|copy|{
            let (build,branch)=self.ready_builds.sample(copy,now)?;
            // An unknown build never becomes a Ready action. Known readback
            // enters the shared CTA only, never the actual click authority.
            let action=copy_action_projection(ctx.state,copy.app_id,Some(copy),||false,
                self.uninstalling.contains_key(&copy.app_id),
                |game|observed_build_needs_update(ctx.state,game,*build,branch));
            (action==MainAction::Play).then_some(copy.app_id)
        }).collect()
    }

    /// The detail/gear surfaces need app-level busy evidence even when the
    /// selected copy has no matching progress tick. Ordinary library and
    /// Ready projections, and the actual launcher/installer gates, are unchanged.
    pub(crate) fn detail_action_for_copy(&mut self, ctx: &Ctx, id: AppId, copy: Option<&InstalledGame>) -> MainAction {
        let action = self.action_for_copy(ctx, id, copy);
        let action = detail_pending_update(ctx.state, id, copy, action);
        let installed = id != 0 && copy.is_some_and(|copy| copy.app_id == id)
            && !is_soundtrack_app(ctx, id);
        let current_active = detail_integrity_stamp(ctx.state, id).is_some_and(|(_, active)| active);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let current_active = current_active || self.pending_integrity_verify.get(&id).is_some_and(|request|
            request.app_id() == id && ctx.state.launch_epoch != 0
                && crate::offline_ui::session_owner(ctx.state) == Some(request.owner())
                && request.matches_context(ctx.state.steam_id, ctx.state.launch_epoch));
        project_detail_integrity_action(action, installed, current_active)
    }

    /// Play, stop, update or change download state from Big Picture / Decky `RunGame`.
    pub(crate) fn run_main_action(&mut self, ctx: &mut Ctx, id: AppId) {
        let installed = ctx.local.games.iter().find(|g| g.app_id == id).cloned();
        if installed.is_none()
            && !ctx.state.apps.as_ref().is_some_and(|a| a.contains_key(&id))
            && self.try_run_shortcut_by_app_id(ctx, id)
        {
            return;
        }
        self.run_copy_action(ctx, id, installed);
    }

    fn try_run_shortcut_by_app_id(&mut self, ctx: &mut Ctx, id: AppId) -> bool {
        if id == 0 || ctx.state.account == "demo" {
            return false;
        }
        if ctx.state.steam_id != 0 && self.account.is_some_and(|a| a != ctx.state.steam_id) {
            return false;
        }
        self.sync_plugin_shortcuts_for_ctx(ctx, true);
        let Some(resolved) = self.resolve_shortcut_launch_by_app_id(id) else {
            return false;
        };
        let egui_ctx = self.egui.clone().unwrap_or_default();
        if let Err(error) = self.request_shortcut(resolved.key, &egui_ctx, ctx) {
            tracing::warn!(app_id = id, "Shortcut launch via run_main_action failed");
            ctx.toast(format_shortcut_error(&error));
        }
        true
    }

    pub(crate) fn run_copy_action(&mut self, ctx: &mut Ctx, id: AppId, installed: Option<InstalledGame>) {
        self.run_copy_action_on(
            ctx, id, installed,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            None,
        );
    }

    pub(crate) fn run_copy_action_on(
        &mut self, ctx: &mut Ctx, id: AppId, installed: Option<InstalledGame>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        volume: Option<local::odin_storage::LibraryId>,
    ) {
        self.run_copy_action_with_entry(ctx,id,installed,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] None);
    }

    pub(crate) fn run_copy_action_with_entry(
        &mut self, ctx: &mut Ctx, id: AppId, installed: Option<InstalledGame>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume: Option<local::odin_storage::LibraryId>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] entry: Option<client::LaunchArgs>,
    ) {
        if installed.as_ref().is_some_and(|g| g.app_id != id) { return; }
        let action = self.action_for_copy(ctx,id,installed.as_ref());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if entry.is_some() && (action != MainAction::Play || installed.is_none()) {
            ctx.toast(t!("Game is unavailable")); return;
        }
        match (action, installed) {
            (MainAction::Play, Some(g)) => {
                let args = self.launch_args_for(id);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let args = if let Some(entry) = entry {
                    match args.accept_detail_entry(ctx.state,&g,entry) {
                        Ok(current) => current,
                        Err(_) => { ctx.toast(t!("The launch target changed during preparation. Press Play again.")); return; }
                    }
                } else { args };
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if ctx.state.online() && ctx.state.account != "demo" {
                    self.send_selected_copy(ctx, &g, volume, args);
                    return;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let args = match volume {
                    Some(volume) => args.with_selected_copy(&g, volume),
                    None => args,
                };
                self.launch_or_notice(ctx, id, g.install_dir, args);
            }
            (MainAction::Running, _) => {
                // AppID-only callers have no proof of what their user saw.
                // Native reviewed stops must use a presentation-bound entry.
                if let Some(command) = LibraryStop::host(ctx.state, id)
                    .and_then(|original| original.command(ctx.state))
                {
                    ctx.send(command);
                } else {
                    ctx.toast(t!("Unavailable"));
                }
            }
            (MainAction::Update, Some(g)) => self.queue_install(ctx, id, Some(g.library.clone())),
            (MainAction::Busy { paused: true, .. }, _) => ctx.send(Command::ResumeDownload { app_id: id }),
            (MainAction::Busy { verifying: false, .. }, _) => ctx.send(Command::PauseDownload { app_id: id }),
            _ => {}
        }
    }

    /// Called after the native foreground has had its current render pass.
    /// Action::Toast uses the existing private feedback route; no save
    /// names, account, or transfer-success language is emitted.
    pub(crate) fn publish_initial_cloud_conflicts(
        &mut self, ctx: &mut Ctx, covered: Option<&InitialCloudConflictKey>, allowed: bool,
    ) {
        let count = self.initial_cloud_conflicts.take_for_display(ctx.state, covered);
        if allowed {
            for _ in 0..count { ctx.toast(t!("Steam Cloud conflict")); }
        }
    }

    /// Used by the handheld install/manage/menu views and their tests.
    pub(crate) fn launch_dialog_pending(&self) -> bool {
        self.launch_dialog_pending_for(false)
    }

    pub(crate) fn launch_dialog_pending_for(&self, big_picture: bool) -> bool {
        self.prefix_choice.is_some()
            || matches!(self.dialog, Some(Dialog::DrmNotice { .. }))
            || (!big_picture && self.cloud_hold.is_some())
    }

    pub(crate) fn has_cloud_hold(&self) -> bool {
        self.cloud_hold.as_ref().is_some_and(|hold| self.cloud_enabled(hold.app))
    }

    pub(crate) fn scoped_cloud_hold_snapshot(&self, state: &client::State)
        -> Option<(client::LaunchScope, model::CloudReport, client::LaunchArgs)>
    {
        let hold = self.cloud_hold.as_ref()?;
        if !self.cloud_enabled(hold.app) || hold.watch.is_some() || hold.cancel_wait.is_some()
            || crate::bigpicture::cloud_conflict::verified_origin(state, &hold.report) != Some(Some(hold.scope))
        { return None; }
        Some((hold.scope, hold.report.clone(), hold.args.clone()))
    }

    pub(crate) fn pending_scoped_cloud_hold(&self, state: &client::State)
        -> Option<(client::LaunchScope, model::CloudReport, client::LaunchArgs,
            Option<crate::bigpicture::cloud_conflict::ChoiceWatch>, Option<std::time::Instant>, bool)>
    {
        let hold = self.cloud_hold.as_ref()?;
        if hold.scope.owner != state.steam_id || hold.scope.login_epoch != state.launch_epoch
            || (hold.watch.is_none() && hold.cancel_wait.is_none() && !hold.cancel_rejected)
        { return None; }
        Some((hold.scope, hold.report.clone(), hold.args.clone(), hold.watch.clone(), hold.cancel_wait, hold.cancel_rejected))
    }

    pub(crate) fn remember_scoped_cloud_work(&mut self, scope: client::LaunchScope, report: &model::CloudReport,
        watch: Option<crate::bigpicture::cloud_conflict::ChoiceWatch>, cancel_wait: Option<std::time::Instant>, rejected: bool)
    {
        if let Some(hold) = self.cloud_hold.as_mut().filter(|hold| hold.scope == scope
            && matches!((&hold.report.review, &report.review), (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a,b)))
        {
            if watch.is_some() || hold.watch.is_none() { hold.watch = watch; }
            hold.cancel_wait = cancel_wait;
            hold.cancel_rejected = rejected;
            if hold.watch.is_some() || hold.cancel_wait.is_some() { hold.draft = None; }
        }
    }

    // The existing f05b981a callers are intentionally retained. Without
    // state, they may retire only a watch that already observed exact admission.
    // A missing installation or merely queued bypass never satisfies this.
    pub(crate) fn clear_scoped_cloud_hold(&mut self,scope:client::LaunchScope,report:&model::CloudReport){
        let admitted=self.cloud_hold.as_ref().is_some_and(|hold|hold.scope==scope
            && hold.watch.as_ref().is_some_and(|watch|watch.admitted_for(scope,report))
            && matches!((&hold.report.review,&report.review),(Some(a),Some(b)) if std::sync::Arc::ptr_eq(a,b)));
        if admitted{self.cloud_hold=None;}
    }

    /// State-aware path for the signed cloud-choice actor receipt. Transport
    /// enqueue, mismatched origin and a late receipt for another review are
    /// never permission to retire this holder.
    pub(crate) fn clear_scoped_cloud_hold_after_receipt(&mut self,state:&client::State,scope:client::LaunchScope,report:&model::CloudReport){
        if scope.owner!=state.steam_id||scope.login_epoch!=state.launch_epoch{return;}
        let terminal=state.matches_applied_launch_outcome(&scope,&client::LaunchOutcome::Started)
            ||state.matches_applied_launch_outcome(&scope,&client::LaunchOutcome::Cancelled);
        let expected=self.cloud_hold.as_ref().filter(|hold|hold.scope==scope)
            .and_then(|hold|hold.watch.as_ref());
        let actor_admitted=state.cloud_choice_receipts.values().any(|(ticket,status)|{
            expected.is_some_and(|watch|&watch.ticket==ticket)&&ticket.owner()==scope.owner&&ticket.epoch()==scope.login_epoch&&ticket.app_id()==scope.app_id
                &&ticket.origin()==Some(scope)&&ticket.matches_review_report(report)
                &&match status{
                    client::CloudChoiceStatus::Accepted{scope:accepted}=>expected.is_some_and(|watch|
                        watch.bypass_mode() && state.cloud_choice_accepted(ticket,*accepted,true)),
                    client::CloudChoiceStatus::Irrevocable|client::CloudChoiceStatus::Completed{..}|client::CloudChoiceStatus::Cancelled=>true,
                    _=>false,
                }
        });
        if (terminal||actor_admitted)&&self.cloud_hold.as_ref().is_some_and(|hold|hold.scope==scope
            &&matches!((&hold.report.review,&report.review),(Some(a),Some(b))if std::sync::Arc::ptr_eq(a,b))){
            self.cloud_hold=None;
        }
    }

    /// Questions the library may need answered whatever page is open (a
    /// Steam Cloud conflict before a game starts): the app draws these
    /// every frame, so a launch from a shortcut, a plugin or another page
    /// isn't left waiting on a dialog that isn't shown.
    pub(crate) fn background_dialogs_for(&mut self, ui: &mut Ui, ctx: &mut Ctx, big_picture: bool) {
        let t = ctx.theme.clone();
        if !big_picture {
            self.cloud_conflict_dialog(ui, &t, ctx);
        }
        self.drm_notice(ui, &t, ctx);
        self.prefix_dialog(ui, &t, ctx);
    }

    // The same app may be installed on more than one volume.
    fn cached_build(&mut self, g: &InstalledGame) -> (u64, &str) {
        let now = std::time::Instant::now();
        let copies = self.builds.entry(g.app_id).or_default();
        if copies.get(&g.library).is_none_or(|(t, stamp, _, _)| *stamp != g.last_updated || now.duration_since(*t).as_secs() >= 10) {
            let (build, branch) = local::manage::installed_build(g);
            copies.insert(g.library.clone(), (now, g.last_updated, build, branch));
        }
        let (_, _, build, branch) = &copies[&g.library];
        (*build, branch)
    }

    fn needs_update(&mut self, ctx: &Ctx, g: &InstalledGame) -> bool {
        if g.state == model::InstallState::UpdateRequired {
            return true;
        }
        let (build, branch) = self.cached_build(g);
        observed_build_needs_update(ctx.state,g,build,branch)
    }

    pub(crate) fn launch_args_for(&self, id: AppId) -> client::LaunchArgs {
        let s = self.games.get(&id);
        let args = client::LaunchArgs::user(self.game_launch_options(id).to_owned())
            .with_controller(s.map(|x| x.controller).unwrap_or(0));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let args = self.game_plugin_wrappers(id).attach(args);
        args
    }

    fn sync_controller_overrides(&self) {
        let map = self
            .games
            .iter()
            .filter(|(_, s)| s.controller != 0)
            .map(|(id, s)| (*id, s.controller))
            .collect();
        client::set_app_controllers(map);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn send_selected_copy(&mut self, ctx: &mut Ctx, game: &InstalledGame,
        selected: Option<local::odin_storage::LibraryId>, args: client::LaunchArgs) {
        let id = game.app_id;
        let mut rows = ctx.local.installations.iter().filter(|row|
            row.app_id == id && (row.library == game.library || row.install_dir == game.install_dir));
        let unique = rows.next().is_some_and(|row| row.library == game.library
            && row.install_dir == game.install_dir && row.state == model::InstallState::Installed)
            && rows.next().is_none();
        if !unique || !ctx.local.incomplete_scans.is_empty() || self.launch_dialog_pending()
            || self.action_for_copy(ctx, id, Some(game)) != MainAction::Play
            || is_soundtrack_app(ctx, id) {
            ctx.toast(t!("Game is unavailable"));
            return;
        }
        let Some(volume) = local::odin_storage::scanned_library(&game.library).ok()
            .filter(|volume| selected.as_ref().is_none_or(|picked| picked == volume)) else {
            ctx.toast(t!("Game is unavailable")); return;
        };
        // Recheck live family occupancy at the final selected-copy admission,
        // after the unrelated installation/volume gates. Spare family copies
        // cannot silently replace the selected/personal copy.
        if let Some(block) = family_launch_block(ctx.state, id) {
            ctx.toast(block.final_launch_notice(ctx.state,id));
            return;
        }
        let Some(ticket) = client::LaunchCopyTicket::issue(ctx.state.steam_id, ctx.state.launch_epoch, game, volume) else {
            ctx.toast(t!("Game is unavailable")); return;
        };
        crate::launch_popup::note_library_copy(ticket.clone());
        ctx.send(Command::LaunchSelected { ticket, args });
        ctx.act(extensions::Action::LibraryLaunchSent(id));
    }

    // Resolve only the original copy, never the first AppID row. Count
    // duplicate paths/volumes before filtering state so partial rows fail closed.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn retry_copy_args(&mut self, ctx: &Ctx, original: &client::LaunchCopyTicket,
    ) -> Option<(InstalledGame, local::odin_storage::LibraryId, client::LaunchArgs)> {
        let id = original.app_id();
        if !ctx.state.online() || ctx.state.account == "demo" || ctx.state.phase != client::state::Phase::LoggedIn
            || !original.matches_context(ctx.state.steam_id, ctx.state.launch_epoch)
            || !ctx.local.incomplete_scans.is_empty() || self.launch_dialog_pending()
            || is_soundtrack_app(ctx, id) { return None; }
        let mut rows = ctx.local.installations.iter().filter(|row| original.matches_row(row));
        let game = rows.next()?;
        if rows.next().is_some() || ctx.local.installations.iter().filter(|row|
            row.app_id == id && (row.library == game.library || row.install_dir == game.install_dir)).count() != 1
            || self.action_for_copy(ctx, id, Some(game)) != MainAction::Play { return None; }
        let volume = local::odin_storage::scanned_library(&game.library).ok()?;
        if !original.retry_candidate(game, &volume) { return None; }
        // A failed launch card is not a reservation. The same pure gate is
        // checked on each eligibility probe and on the actual Retry press.
        if family_launch_block(ctx.state, id).is_some() { return None; }
        Some((game.clone(), volume, self.launch_args_for(id)))
    }

    /// The game's main button, like Steam's: Play, Update, or what's running.
    /// Start a game, or — the first time a Steam-DRM game is launched — show
    /// the one-time notice about the background Steam instance first.
    fn launch_or_notice(&mut self, ctx: &mut Ctx, id: AppId, install_dir: PathBuf, args: client::LaunchArgs) {
        // Soundtracks are content, not launchable games. Guard the last step
        // so shortcuts and other old callers cannot start audio as a game.
        if is_soundtrack_app(ctx, id) {
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if offline_update_required(ctx.state.online(), ctx.local, id, &install_dir) {
            ctx.toast(t!("Update required"));
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if ctx.state.online() && ctx.state.account != "demo" {
            let mut rows = ctx.local.installations.iter().filter(|g| g.app_id == id && g.install_dir == install_dir);
            let game = rows.next().cloned();
            if let Some(game) = game.filter(|_| rows.next().is_none()) {
                self.send_selected_copy(ctx, &game, None, args);
            } else {
                ctx.toast(t!("Game is unavailable"));
            }
            return;
        }
        if let Some(block) = family_launch_block(ctx.state, id) {
            ctx.toast(block.final_launch_notice(ctx.state,id));
            return;
        }
        // ARM confirms the current route in the session. A cold synchronous
        // lookup here would block Play just to discard the legacy notice.
        let is_drm = !client::STANDALONE_ARM
            && ctx.state.apps.as_ref().and_then(|a| a.get(&id)).is_some_and(|o| is_steam_drm(&client::launch_mode_cached(o, &install_dir)));
        // ARM has a per-launch handoff dialog instead of a remembered blanket approval.
        let acked = client::STANDALONE_ARM || self.flags.as_ref().is_some_and(|f| f.lock().unwrap().drm_host_ack);
        if is_drm && !acked {
            self.dialog = Some(Dialog::DrmNotice { id, install_dir, args });
        } else {
            ctx.send(Command::Launch { app_id: id, install_dir, args });
            ctx.act(extensions::Action::LibraryLaunchSent(id));
        }
    }

    fn play_button(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, g: &InstalledGame) {
        let id = g.app_id;
        if is_soundtrack_app(ctx, id) {
            if w::button(ui, t, Some(icons::FOLDER), t!("Browse files"), w::Kind::Secondary, w::Size::Lg).clicked() {
                local::open_folder(&soundtrack_browse_dir(ctx, id, g));
            }
            return;
        }
        let busy = ctx.state.downloads.get(&id).filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)).cloned();
        if let Some(d) = busy {
            let what = if d.verifying() { t!("Verifying…") } else { t!("Updating…") };
            let label = format!("{what} {}%", (d.fraction() * 100.0) as u32);
            if ui.add_enabled_ui(true, |ui| w::button(ui, t, Some(icons::DOWNLOAD), &label, w::Kind::Secondary, w::Size::Lg)).inner.on_hover_text(t!("Open Downloads")).clicked() {
                ctx.navigate("downloads", None);
            }
        } else if ctx.state.download_queue.contains(&id) {
            ui.add_enabled_ui(false, |ui| w::button(ui, t, Some(icons::CLOCK), t!("Queued"), w::Kind::Secondary, w::Size::Lg));
        } else if ctx.state.playing == Some(id) {
            ui.add_enabled_ui(false, |ui| w::button(ui, t, Some(icons::PLAY), t!("Running"), w::Kind::Play, w::Size::Lg));
        } else if ctx.state.launching == Some(id) {
            ui.add_enabled_ui(false, |ui| w::button(ui, t, Some(icons::CLOCK), t!("Launching…"), w::Kind::Play, w::Size::Lg));
        } else if update_blocks_play(ctx.state, g, || self.needs_update(ctx, g)) {
            if w::button(ui, t, Some(icons::DOWNLOAD), t!("Update"), w::Kind::Primary, w::Size::Lg).clicked() {
                self.queue_install(ctx, id, Some(g.library.clone()));
            }
        } else if w::button(ui, t, Some(icons::PLAY), t!("Play"), w::Kind::Play, w::Size::Lg).clicked() {
            let args = self.launch_args_for(id);
            self.launch_or_notice(ctx, id, g.install_dir.clone(), args);
        }
    }

    /// One-time notice before a Steam-DRM game first launches.
    fn drm_notice(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(Dialog::DrmNotice { id, install_dir, args }) = &self.dialog else { return };
        let (id, install_dir, args) = (*id, install_dir.clone(), args.clone());
        let name = ctx.state.app_name(id).unwrap_or_default().to_string();
        let steam_root = local::find_steam_root();
        let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let mut play = false;
        ui::widgets::modal(ui.ctx(), egui::Id::unique(("drm-notice", id))).show(ui.ctx(), |ui| {
            ui.set_width(480.0);
            ui.label(w::text(icons::SHIELD, 28.0, t.accent));
            ui.label(w::text_bold(t!("Before {name} starts", name = name), 20.0, t.text));
            ui.add_space(6.0);
            let headless = ctx.state.online()
                && ctx.state.apps.as_ref().and_then(|a| a.get(&id)).is_some_and(|o| matches!(client::launch_mode_cached(o, &install_dir), client::LaunchMode::HeadlessHost { .. }));
            let body = if headless {
                t!("{name} gets its Steam features (and Steam DRM check) from your own Steam. Aurora starts a limited, windowless copy of it — no store, friends or web browser — signs in, and closes it again when you quit the game.", name = name)
            } else {
                t!("{name} is protected by Steam DRM, so Aurora starts the official Steam client minimized in the background (no window) and closes it again when you quit the game.", name = name)
            };
            ui.add(egui::Label::new(w::text(body, 14.0, t.text_dim)).wrap());
            ui.add_space(10.0);
            match &steam_root {
                Some(r) => {
                    ui.label(w::text(t!("Using your Steam install:"), 12.5, t.text_faint));
                    ui.label(w::text(r.display().to_string(), 12.5, t.text).monospace());
                }
                None => {
                    ui.add(egui::Label::new(w::text(format!("{}  {}", icons::WARNING, t!("No Steam install found. Install Steam and sign in to it once, then try again.")), 13.0, t.away)).wrap());
                }
            }
            ui.add_space(8.0);
            if headless {
                ui.add(egui::Label::new(w::text(t!("Close the official Steam first if it's open — only one Steam can run at a time."), 12.5, t.text_faint)).wrap());
            }
            ui.add(egui::Label::new(w::text(t!("This signs in with your own Steam account through an unofficial client; use it at your own risk."), 12.5, t.text_faint)).wrap());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let can = steam_root.is_some();
                if ui.add_enabled_ui(can, |ui| w::button(ui, t, Some(icons::PLAY), t!("Play"), w::Kind::Play, w::Size::Md)).inner.clicked() {
                    play = true;
                    close = true;
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });
        if play {
            // The notice may outlive the running-copy report. Recheck here
            // without interfering with Cancel or recording a launch receipt.
            if let Some(block) = family_launch_block(ctx.state, id) {
                ctx.toast(block.final_launch_notice(ctx.state,id));
            } else {
                if let Some(f) = &self.flags {
                    f.lock().unwrap().drm_host_ack = true;
                }
                ctx.send(Command::Launch { app_id: id, install_dir, args });
                ctx.act(extensions::Action::LibraryLaunchSent(id));
            }
        }
        if close {
            self.dialog = None;
        }
    }

    fn open_classic_uninstall(&mut self, ctx:&Ctx, game:&InstalledGame) {
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        {
            let scope=(ctx.state.steam_id,ctx.state.launch_epoch);
            let review=(||{
                if !reviewed_uninstall_target(ctx,game) {return Err(t!("Game is unavailable").to_owned());}
                let volume=local::odin_storage::scanned_library(&game.library)
                    .map_err(|_|t!("Game is unavailable").to_owned())?;
                local::manage::UninstallReview::capture(scope.0,scope.1,game,&volume)
            })();
            // Capture once at the intent to review; never adopt a new mount
            // or installation from a later confirmation frame.
            self.classic_uninstall=Some(ClassicUninstallReview{scope,game:game.clone(),review});
        }
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let _=(ctx,game);
        self.dialog=Some(Dialog::Uninstall);
    }

    fn dialogs(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId, name: &str, installed: Option<&InstalledGame>) {
        if !matches!(self.dialog, Some(Dialog::Uninstall)) {
            return;
        }
        let mut close = false;
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let Some(captured)=self.classic_uninstall.clone() else { self.dialog=None;return; };
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let g=&captured.game;
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let Some(g) = installed else {
            self.dialog = None;
            return;
        };
        if self.uninstalling.contains_key(&g.app_id) {
            self.dialog = None;
            return;
        }
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let review_reason=match &captured.review {
            Err(reason)=>Some(reason.as_str()),
            Ok(review) if id!=g.app_id || captured.scope!=(ctx.state.steam_id,ctx.state.launch_epoch)
                || !reviewed_uninstall_target(ctx,g)
                || !installed.is_some_and(|current|review.matches(captured.scope.0,captured.scope.1,current))
                =>Some(t!("The game or its installation has changed. Return to the game and try again.")),
            Ok(_)=>None,
        };
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let review_reason:Option<&str>=None;
        let blocked = review_reason.or_else(||uninstall_block(ctx.state, self.uninstalling.contains_key(&g.app_id), g.app_id));
        let shown_name=if id==g.app_id{name}else{g.name.as_str()};
        ui::widgets::modal(ui.ctx(), egui::Id::unique(("uninstall", g.app_id))).show(ui.ctx(), |ui| {
            ui.set_width(460.0);
            ui.label(w::text(icons::TRASH, 28.0, t.danger));
            ui.label(w::text_bold(t!("Uninstall {name}?", name = shown_name), 20.0, t.text));
            ui.add_space(4.0);
            ui.add(egui::Label::new(w::text(t!("This deletes {size} from:", size = ui::bytes(g.size_on_disk)), 14.0, t.text_dim)).wrap());
            ui.label(w::text(g.install_dir.display().to_string(), 13.0, t.text).monospace());
            ui.add_space(4.0);
            ui.add(egui::Label::new(w::text(t!("Saves kept inside the game folder are deleted too. Steam Cloud saves aren't affected."), 12.5, t.text_faint)).wrap());
            if let Some(reason) = blocked {
                ui.label(w::text(format!("{}  {}", icons::WARNING, reason), 13.0, t.away));
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let go = ui.add_enabled_ui(blocked.is_none(), |ui| w::button(ui, t, Some(icons::TRASH), t!("Uninstall"), w::Kind::Danger, w::Size::Md)).inner.clicked();
                if go && blocked.is_none() {
                    // The exact review goes through the same admission as the
                    // native menu. No capture, lookup or mount adoption here.
                    #[cfg(all(target_os="linux",target_arch="aarch64"))]
                    if let Ok(review)=captured.review.clone(){
                        close=self.start_uninstall_bg(ctx,ui.ctx().clone(),g.clone(),shown_name.to_owned(),review);
                    }
                    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
                    {
                        close=self.start_uninstall_bg(ctx,ui.ctx().clone(),g.clone(),shown_name.to_owned());
                    }
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.dialog = None;
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            { self.classic_uninstall=None; }
        }
    }
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
#[derive(Clone)]
struct ClassicUninstallReview {
    scope:(u64,u64),
    game:InstalledGame,
    review:Result<local::manage::UninstallReview,String>,
}

/// One queued job can consume admission once. Retiring a scope also revokes
/// the exact transferred review, because admission is only a dispatch gate,
/// not permission to bypass the worker's later stage and apply guards.
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
#[derive(Clone)]
struct UninstallAdmission {
    scope:(u64,u64),
    state:Arc<std::sync::atomic::AtomicU8>,
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl UninstallAdmission {
    fn new(scope:(u64,u64))->Option<Self>{
        (scope.0!=0&&scope.1!=0).then(||Self{scope,state:Arc::new(std::sync::atomic::AtomicU8::new(0))})
    }
    fn revoke(&self){
        let _=self.state.compare_exchange(0,2,std::sync::atomic::Ordering::AcqRel,std::sync::atomic::Ordering::Acquire);
    }
    fn admit(&self)->bool{
        self.state.compare_exchange(0,1,std::sync::atomic::Ordering::AcqRel,std::sync::atomic::Ordering::Acquire).is_ok()
    }

    fn retire_for_context(
        &self,
        context: (u64, u64),
        session_retired: bool,
        revoke_review: impl FnOnce(),
    ) {
        if session_retired || self.scope != context {
            // Revoke the shared worker grant first. A worker racing to admit
            // cannot carry a still-live review past this retirement.
            revoke_review();
            self.revoke();
        }
    }
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn exact_uninstall_copy<'a>(game:&InstalledGame,rows:impl Iterator<Item=&'a InstalledGame>)->bool{
    let mut relevant=rows.filter(|row|row.app_id==game.app_id &&
        (row.library==game.library||row.install_dir==game.install_dir));
    relevant.next().is_some_and(|row| row.state==model::InstallState::Installed
        && row.library==game.library && row.install_dir==game.install_dir) && relevant.next().is_none()
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn reviewed_uninstall_target(ctx:&Ctx,game:&InstalledGame)->bool{
    crate::offline_ui::session_owner(ctx.state)==Some(ctx.state.steam_id)
        &&ctx.state.launch_epoch!=0&&ctx.local.incomplete_scans.is_empty()
        &&game.state==model::InstallState::Installed
        &&exact_uninstall_copy(game,ctx.local.installations.iter())
}

/// An optional list is supplied only by a trusted full all-volume rescan;
/// same_scope and own_authorization are separate positive witnesses.
fn app_shortcut_cleanup_allowed(app:AppId,complete_scan:Option<&[InstalledGame]>,
    same_scope:bool,own_authorization:bool)->bool {
    app!=0&&same_scope&&own_authorization&&complete_scan.is_some_and(|rows|rows.iter().all(|row|row.app_id!=app))
}

fn uninstall_cleanup_warning(name: &str) -> String {
    // Compose existing localized status labels. No paths or raw I/O errors
    // reach this receipt, and the next action is storage review, not uninstall.
    format!(
        "{} · {} {}: {} · {}",
        t!("{name} was uninstalled", name = name),
        icons::WARNING,
        t!("Clear"),
        t!("Failed"),
        t!("Recheck storage"),
    )
}

#[cfg(test)]
#[test]
fn w34_uninstall_cleanup_warning_keeps_success_and_storage_recovery() {
    let name = "Synthetic game";
    let text = uninstall_cleanup_warning(name);
    let committed = t!("{name} was uninstalled", name = name).to_string();
    let cleanup = format!("{}: {}", t!("Clear"), t!("Failed"));
    let storage = t!("Recheck storage").to_string();
    assert!(text.starts_with(committed.as_str()));
    assert!(text.contains(cleanup.as_str()));
    assert!(text.ends_with(storage.as_str()));
    assert!(!contains_raw_path(&text));
}

/// A game being uninstalled in the background.
struct Uninstalling {
    name: String,
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    admission:UninstallAdmission,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    review: local::manage::UninstallReview,
    progress: Arc<Progress>,
    result: Arc<Mutex<Option<Result<local::manage::UninstallCompletion, String>>>>,
}

impl Library {
    /// Report uninstalls that ended, and refresh the installed games.
    fn finish_uninstalls(&mut self, ctx: &mut Ctx) {
        let done: Vec<AppId> = self.uninstalling.iter().filter(|(_, j)| j.result.lock().unwrap().is_some()).map(|(id, _)| *id).collect();
        for id in done {
            let Some(job) = self.uninstalling.remove(&id) else { continue };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.invalidate_qa_check(id);
            let name = job.name;
            match job.result.lock().unwrap().take() {
                Some(Ok(local::manage::UninstallCompletion::Committed)) => {
                    // An AppID shortcut belongs to the app, not to the one
                    // uninstalled copy. This completion has no trusted,
                    // same-generation complete all-volume rescan receipt.
                    // Retain the shortcut; ReloadLocal below is asynchronous.
                    // No unverified snapshot is passed as a complete scan.
                    if app_shortcut_cleanup_allowed(id,None,false,false)
                        && crate::links::remove_desktop_shortcuts(id)>0 {
                        ctx.toast(t!("{name} was uninstalled and its desktop shortcut removed", name = name));
                    }else{ctx.toast(t!("{name} was uninstalled", name = name));}
                }
                Some(Ok(local::manage::UninstallCompletion::CommittedWithCleanupWarning)) => {
                    tracing::warn!(app_id = id, "Game uninstall committed; temporary cleanup incomplete");
                    ctx.toast(uninstall_cleanup_warning(&name));
                }
                Some(Err(e)) => {
                    tracing::warn!(app_id = id, "Game uninstall failed before commit");
                    ctx.toast(format_generic_io_error(&e));
                }
                None => {}
            }
            ctx.act(extensions::Action::ReloadLocal);
        }
    }
}

fn viewport_visible(ui: &Ui) -> bool {
    ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true))
}

/// The play button while a game is being deleted: red, filling up, like Steam.
/// The Play button while shaders compile: Play's green, a spinner and the
/// percentage inside, and a lighter fill that grows with the progress.
fn compile_bar(ui: &mut Ui, t: &Theme, done: u32, total: u32) {
    let fraction = if total > 0 { done.min(total) as f32 / total as f32 } else { 0.0 };
    let label = if total > 0 {
        t!("Compiling shaders… {pct}%", pct = (fraction * 100.0).floor() as u32)
    } else {
        t!("Compiling shaders…").to_string()
    };
    busy_bar(ui, t, label, fraction);
}

/// The Play button's place while something runs before the game starts.
fn busy_bar(ui: &mut Ui, t: &Theme, label: String, fraction: f32) {
    let galley = ui.painter().layout_no_wrap(label, w::font_semibold(16.0), Color32::WHITE);
    let spinner = 18.0;
    let (rect, _) = ui.allocate_exact_size(vec2((galley.size().x + spinner + 58.0).max(240.0), 48.0), Sense::hover());
    let r = t.corner_small();
    let p = ui.painter();
    p.rect_filled(rect, r, t.play);
    let fill = Rect::from_min_size(rect.min, vec2(rect.width() * fraction, rect.height()));
    p.rect_filled(fill, r, Color32::WHITE.gamma_multiply(0.18));
    let x = rect.center().x - (spinner + 10.0 + galley.size().x) / 2.0;
    let spin = Rect::from_center_size(pos2(x + spinner / 2.0, rect.center().y), vec2(spinner, spinner));
    egui::Spinner::new().size(spinner).color(Color32::WHITE).paint_at(ui, spin);
    ui.painter().galley(pos2(x + spinner + 10.0, rect.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
}

fn uninstall_bar(ui: &mut Ui, t: &Theme, fraction: f32) {
    let label = t!("Uninstalling… {pct}%", pct = (fraction.clamp(0.0, 1.0) * 100.0).round() as u32);
    let galley = ui.painter().layout_no_wrap(format!("{}  {label}", icons::TRASH), w::font_semibold(16.0), t.danger);
    let (rect, _) = ui.allocate_exact_size(vec2((galley.size().x + 48.0).max(220.0), 48.0), Sense::hover());
    let r = t.corner_small();
    let p = ui.painter();
    p.rect_filled(rect, r, t.danger.gamma_multiply(0.14));
    let fill = Rect::from_min_size(rect.min, vec2(rect.width() * fraction.clamp(0.0, 1.0), rect.height()));
    p.rect_filled(fill, r, t.danger.gamma_multiply(0.35));
    p.rect_stroke(rect, r, Stroke::new(1.0, t.danger.gamma_multiply(0.5)), egui::StrokeKind::Inside);
    p.galley(pos2(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0), galley, t.danger);
}

/// Checkboxes in `cols` columns; returns the index of the one clicked.
fn check_grid(ui: &mut Ui, t: &Theme, id: &str, cols: usize, items: impl Iterator<Item = (bool, String)>) -> Option<usize> {
    let mut hit = None;
    let col_w = (ui.available_width() - 16.0 * (cols as f32 - 1.0)) / cols as f32;
    egui::Grid::new(id).num_columns(cols).spacing(vec2(16.0, 2.0)).min_col_width(col_w).max_col_width(col_w).show(ui, |ui| {
        for (i, (on, label)) in items.enumerate() {
            let mut v = on;
            if w::check(ui, t, &mut v, w::text(label, 13.0, t.text)).changed() {
                hit = Some(i);
            }
            if i % cols == cols - 1 {
                ui.end_row();
            }
        }
    });
    hit
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn fs4_free(path: &std::path::Path) -> Option<u64> {
    fs4::available_space(path).ok()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod install_storage {
    use super::*;
    use local::odin_storage::{LibraryId, Space, StorageError};
    use std::sync::OnceLock;

    pub(crate) fn message(error: StorageError) -> &'static str {
        use StorageError::*;
        match error {
            DownloadBusy => t!("A download is in progress"),
            Unavailable => t!("This library is offline"),
            LibraryChanged | ConfirmationRequired => t!("Storage changed. Select the library again."),
            ReadOnly => t!("This drive is read-only"),
            PermissionDenied => t!("No permission to write to this library"),
            SpaceUnknown => t!("Free space is unknown"),
            Full => t!("This drive is full"),
            Occupied => t!("The installation folder already exists"),
            GameMissing => t!("The original game folder is unavailable"),
            UnsafeDirectory => t!("The library folder is unsafe"),
            IdentityUnknown => t!("Could not identify this drive"),
            Insufficient { .. } | SizeOverflow => t!("Not enough space for this installation"),
            SizeUnknown => t!("Unknown"),
        }
    }

    // Client errors arrive as strings. Leave unrelated service messages intact.
    pub(crate) fn failure(reason: &str) -> String {
        use StorageError::*;
        let raw = reason.strip_prefix("disk error: ").unwrap_or(reason);
        if let Some(tail) = raw.strip_prefix("Insufficient space: need ") {
            if let Some((need, free)) = tail.strip_suffix(" available").and_then(|s| s.split_once(" bytes, ")) {
                if let (Ok(need), Ok(free)) = (need.parse::<u64>(), free.parse::<u64>()) {
                    return format!("{}   {} / {}", t!("Not enough space for this installation"), ui::bytes(need), ui::bytes(free));
                }
            }
        }
        for error in [DownloadBusy, Unavailable, GameMissing, Occupied, UnsafeDirectory, ConfirmationRequired, IdentityUnknown, LibraryChanged,
            ReadOnly, PermissionDenied, SpaceUnknown, Full, SizeUnknown, SizeOverflow]
        {
            if error.to_string() == raw {
                return message(error).into();
            }
        }
        // CDN status errors carry the full manifest URL. Show a short,
        // translated reason instead of raw request details.
        if let Some(code) = http_status(raw) {
            return match code {
                401 | 403 => t!("The download server refused access (HTTP {code}). Retry later from Downloads.", code = code),
                404 => t!("The download content was not found (HTTP {code}). Check for an update and retry.", code = code),
                429 | 500..=599 => t!("The download server is busy (HTTP {code}). Retry later from Downloads.", code = code),
                _ => t!("The download server returned an error (HTTP {code}).", code = code),
            };
        }
        reason.to_owned()
    }

    fn http_status(raw: &str) -> Option<u16> {
        let rest = &raw[raw.find("HTTP status ")?..];
        let open = rest.find('(')?;
        let digits: String = rest[open + 1..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u16>().ok().filter(|c| (400..600).contains(c))
    }

    #[cfg(test)]
    mod failure_tests {
        use super::{failure, message};
        use local::odin_storage::StorageError;

        #[test]
        fn cdn_status_errors_hide_urls_and_keep_the_code() {
            let raw = "download failed: HTTP status client error (403 Forbidden) for url (https://cdn.example/depot/1/manifest/2/5/3)";
            let shown = failure(raw);
            assert!(shown.contains("403"));
            assert!(!shown.contains("https://"));
            assert!(!shown.contains("manifest"));
            let busy = failure("download failed: HTTP status server error (503 Service Unavailable) for url (https://x/y)");
            assert!(busy.contains("503") && !busy.contains("https://"));
            assert_eq!(failure("some other service message"), "some other service message");
        }

        #[test]
        fn storage_errors_surface_clear_space_and_unmounted_diagnostics() {
            let low = StorageError::Insufficient {
                required: 4 * 1024 * 1024 * 1024,
                available: 1024 * 1024 * 1024,
            };
            let direct = failure(&low.to_string());
            assert!(direct.contains(message(low)));
            assert!(direct.contains("GB"));
            let prefixed = failure(&format!("disk error: {low}"));
            assert_eq!(prefixed, direct);

            for err in [
                StorageError::Unavailable,
                StorageError::Full,
                StorageError::ReadOnly,
                StorageError::PermissionDenied,
                StorageError::Occupied,
                StorageError::LibraryChanged,
                StorageError::SpaceUnknown,
            ] {
                assert_eq!(failure(&err.to_string()), message(err));
                assert_eq!(failure(&format!("disk error: {err}")), message(err));
            }
        }
    }

    pub(crate) type Probe = Result<(LibraryId, Space), StorageError>;
    type Rows = Vec<(PathBuf, Probe)>;

    // Use the actual mount name; /mnt and /media can also contain USB or
    // internal disks. The main library is not necessarily the default copy.
    pub(crate) fn location(
        path: &std::path::Path, main: &std::path::Path, mount: Option<&std::path::Path>,
    ) -> String {
        let role = if path == main { t!("Main library") } else { t!("Additional library") };
        match mount.and_then(|p| p.file_name()).and_then(|n| n.to_str())
            .filter(|n| !n.chars().any(char::is_control))
        {
            Some(name) => format!("{role} · {name}"),
            None => role.into(),
        }
    }

    pub(crate) fn destination(path: &std::path::Path, main: &std::path::Path, probe: &Probe) -> String {
        let mount = probe.as_ref().ok().map(|(id, _)| id.mount_point());
        format!("{}   ·   {}", location(path, main, mount), path.display())
    }

    pub(crate) fn label(probe: &Probe) -> String {
        match probe {
            Ok((_, space)) if space.available > 0 => t!("{free} free", free = ui::bytes(space.available)),
            Ok(_) => message(StorageError::Full).into(),
            Err(error) => message(*error).into(),
        }
    }

    #[derive(Clone, Default)]
    pub(crate) struct Picker {
        owner: Option<SteamId>,
        root: PathBuf,
        known: Vec<PathBuf>,
        pub rows: Arc<OnceLock<Rows>>,
        selected: Option<LibraryId>,
    }

    impl Picker {
        // Each worker owns only its original cell. Refresh discards late results.
        pub(crate) fn refresh(&mut self, ui: &Ui, owner: SteamId, root: &std::path::Path, known: &[PathBuf], choice: &mut PathBuf, force: bool) {
            let same = self.owner == Some(owner) && self.root == root;
            if same && self.known == known && (!force || self.rows.get().is_none()) {
                return;
            }
            if !same {
                self.selected = None;
                choice.clear();
            }
            self.owner = Some(owner);
            self.root = root.to_owned();
            self.known = known.to_vec();
            self.restart(ui, choice);
        }

        pub(super) fn restart(&mut self, ui: &Ui, choice: &std::path::Path) {
            self.rows = Arc::new(OnceLock::new());
            let (root, known, choice) = (self.root.clone(), self.known.clone(), choice.to_owned());
            let (cell, ctx) = (self.rows.clone(), ui.ctx().clone());
            let job = std::thread::Builder::new().name("install-libraries".into()).spawn(move || {
                let mut paths = local::install_locations(&root, Some(&choice));
                for path in known {
                    if path.is_absolute() && !paths.contains(&path) {
                        paths.push(path);
                    }
                }
                let rows = paths.into_iter().map(|path| {
                    let result = local::odin_storage::preview(&path, None);
                    (path, result)
                }).collect();
                let _ = cell.set(rows);
                ctx.request_repaint();
            });
            if job.is_err() {
                let _ = self.rows.set(vec![(self.root.clone(), Err(StorageError::Unavailable))]);
            }
        }

        pub(crate) fn select(&mut self, choice: &mut PathBuf, path: &std::path::Path, probe: &Probe) {
            *choice = path.to_owned();
            self.selected = probe.as_ref().ok().map(|(id, _)| id.clone());
        }

        // A retained path alone cannot put a checkmark on a replacement card.
        pub(crate) fn marks_selected(&self, choice: &std::path::Path, path: &std::path::Path, probe: &Probe) -> bool {
            choice == path && probe.as_ref().is_ok_and(|(id, _)| self.selected.as_ref() == Some(id))
        }

        pub(crate) fn checked(&self, path: &std::path::Path) -> Result<(&LibraryId, Space), &'static str> {
            let rows = self.rows.get().ok_or_else(|| t!("Checking storage…"))?;
            if path.as_os_str().is_empty() {
                return Err(t!("Choose an install location"));
            }
            let probe = rows.iter().find(|(p, _)| p == path).ok_or_else(|| t!("Target unavailable"))?;
            let (id, space) = probe.1.as_ref().map_err(|e| if *e==StorageError::Unavailable {
                t!("Target unavailable")
            } else { message(*e) })?;
            if self.selected.as_ref() != Some(id) {
                return Err(message(StorageError::LibraryChanged));
            }
            space.require_peak(Some(0)).map_err(message)?;
            Ok((id, *space))
        }
    }
}

pub(crate) struct InstallDialog {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    consent_revision: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    picker: install_storage::Picker,
    app: AppId,
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    libraries: Vec<std::path::PathBuf>,
    library: std::path::PathBuf,
    desktop: bool,
    /// The build to download, "windows" or "linux".
    platform: String,
    /// Offer the choice: a Linux system and a game with both builds.
    choose_platform: bool,
}

impl InstallDialog {
    pub(crate) fn new(app: AppId, ctx: &Ctx) -> Self {
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let mut libraries = ctx.local.libraries.clone();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if libraries.is_empty() {
            let default = client::store::config_dir().join("Library");
            let _ = std::fs::create_dir_all(default.join("steamapps"));
            libraries.push(default);
        }
        let owned = ctx.state.apps.as_ref().and_then(|a| a.get(&app));
        let choose_platform = cfg!(not(windows)) && owned.is_some_and(|o| client::download::has_build(o, "linux") && client::download::has_build(o, "windows"));
        let platform = owned.map(client::download::default_platform).unwrap_or("windows").into();
        // Pick the library with the most free space.
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let library = libraries.iter().max_by_key(|l| fs4_free(l).unwrap_or(0)).cloned().unwrap_or_default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let library = PathBuf::new();
        Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            picker: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            consent_revision: ctx.state.download_consent_revision(),
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            libraries,
            app, library, desktop: true, platform, choose_platform
        }
    }

    /// Same request and current owner as the new-install worker.
    fn size(&self, ctx: &Ctx, account: Option<model::SteamId>, settings: &GameSettings) -> CurrentInstallEstimate {
        scoped_new_install_estimate(ctx, account, self.app, self.platform.as_str(), settings)
    }
}

/// A known subtotal is still useful for a conservative existing free-space
/// check, but it is not the displayable total of an incomplete PICS result.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct InstallDepotEstimate {
    pub(crate) lower_bound: u64,
    pub(crate) total: Option<u64>,
}

/// Exact current catalog/request witness, including equal-byte manifest
/// or entitlement changes. Never a download permission.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CurrentInstallEstimate {
    pub(crate) owner: model::SteamId,
    pub(crate) login: u64,
    pub(crate) app: AppId,
    pub(crate) request: client::download::NewInstallEstimate,
}

impl CurrentInstallEstimate {
    pub(crate) fn bytes(&self) -> InstallDepotEstimate {
        InstallDepotEstimate { lower_bound: self.request.lower_bound, total: self.request.total }
    }
}

fn scoped_new_install_estimate(ctx: &Ctx, account: Option<model::SteamId>, id: AppId,
    platform: &str, settings: &GameSettings) -> CurrentInstallEstimate {
    let state=ctx.state;
    if state.steam_id==0 || account!=Some(state.steam_id) || state.launch_epoch==0
        || state.phase!=client::state::Phase::LoggedIn || !state.online()
        || ctx.local.games.iter().any(|g|g.app_id==id) {
        return CurrentInstallEstimate::default();
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    if !state.held.catalog_ready { return CurrentInstallEstimate::default(); }
    let Some(apps)=state.apps.as_ref() else { return CurrentInstallEstimate::default() };
    let Some(app)=apps.get(&id).filter(|app|app.app_id==id && !app.is_dlc()) else {
        return CurrentInstallEstimate::default();
    };
    // Resolve with the exact existing worker preferences; this is read-only.
    let (language,branch)=game_download_preferences(&settings.language,&settings.branch,None,Some(app));
    let req=client::download::InstallRequest {
        app_id:id, library:Default::default(),
        #[cfg(all(target_os="linux",target_arch="aarch64"))] target:None,
        steam_root:Default::default(), branch,language,
        skip_dlc:settings.disabled_dlc.iter().copied().collect(),
        add_dlc:settings.enabled_dlc.iter().copied().collect(),platform:platform.into(),
    };
    let owned=apps.keys().copied().collect();
    CurrentInstallEstimate { owner:state.steam_id,login:state.launch_epoch,app:id,
        request:client::download::new_install_estimate(app,&owned,&req) }
}

#[cfg(test)]
pub(crate) fn install_depot_estimate(
    app: Option<&model::OwnedApp>, platform: &str,
) -> InstallDepotEstimate {
    let Some(app) = app else { return InstallDepotEstimate::default() };
    let mut lower_bound = 0_u64;
    let mut complete = true;
    let mut any = false;
    for depot in app.depots.iter().filter(|depot| {
        depot.dlc_app.is_none() && !depot.shared_install
            && (depot.os.is_empty() || depot.os.split(',').any(|os| os.trim() == platform))
    }) {
        any = true;
        let Some((gid, bytes)) = depot.manifest("public") else {
            complete = false;
            continue;
        };
        // PICS may supply zero for a missing size. A numeric subtotal from
        // other depots must not pass as the size of the full chosen build.
        complete &= gid != 0 && bytes != 0;
        match lower_bound.checked_add(bytes) {
            Some(next) => lower_bound = next,
            None => {
                lower_bound = u64::MAX;
                complete = false;
            }
        }
    }
    InstallDepotEstimate {
        lower_bound,
        total: (any && complete).then_some(lower_bound),
    }
}

#[cfg(test)]
mod install_estimate_tests {
    use super::*;

    fn sample(os: &str, manifest: Option<(u64, u64)>) -> model::DepotInfo {
        model::DepotInfo {
            os: os.to_owned(),
            manifests: manifest.into_iter()
                .map(|(gid, bytes)| ("public".to_owned(), gid, bytes)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn w52_install_estimate_keeps_filters_and_distinguishes_incomplete_from_total() {
        let empty = InstallDepotEstimate::default();
        assert_eq!(install_depot_estimate(None, "linux"), empty);
        assert_eq!(install_depot_estimate(Some(&model::OwnedApp::default()), "linux"), empty);
        let app = model::OwnedApp {
            depots: vec![
                sample("windows", Some((1, 29))),
                sample("macos, linux", Some((2, 11))),
                sample("", Some((3, 7))),
                model::DepotInfo { dlc_app: Some(42), ..sample("", None) },
                model::DepotInfo { shared_install: true, ..sample("", Some((4, u64::MAX))) },
            ],
            ..Default::default()
        };
        assert_eq!(install_depot_estimate(Some(&app), "linux"),
            InstallDepotEstimate { lower_bound: 18, total: Some(18) });
        assert_eq!(install_depot_estimate(Some(&app), "windows"),
            InstallDepotEstimate { lower_bound: 36, total: Some(36) });
        for manifest in [None, Some((0, 0)), Some((5, 0)), Some((0, 3))] {
            let mut partial = app.clone();
            partial.depots.push(sample("linux", manifest));
            assert_eq!(install_depot_estimate(Some(&partial), "linux"),
                InstallDepotEstimate {
                    lower_bound: 18 + manifest.map_or(0, |(_, bytes)| bytes),
                    total: None,
                });
            assert_eq!(install_depot_estimate(Some(&partial), "windows").total, Some(36));
        }
    }

    #[test]
    fn w52_install_estimate_saturates_gate_but_never_displays_overflow_as_total() {
        for sizes in [[u64::MAX - 7, 8], [8, u64::MAX - 7], [u64::MAX, u64::MAX]] {
            let app = model::OwnedApp {
                depots: sizes.into_iter().map(|size| sample("", Some((1, size)))).collect(),
                ..Default::default()
            };
            assert_eq!(install_depot_estimate(Some(&app), "windows"),
                InstallDepotEstimate { lower_bound: u64::MAX, total: None });
        }
        let exact = model::OwnedApp {
            depots: vec![sample("", Some((1, u64::MAX - 7))), sample("", Some((2, 7)))],
            ..Default::default()
        };
        assert_eq!(install_depot_estimate(Some(&exact), "linux"),
            InstallDepotEstimate { lower_bound: u64::MAX, total: Some(u64::MAX) });
    }
}


/// "Library home": a solid grey button, a lighter grey while hovered. It is
/// never transparent, so it reads as a button whether or not it is open.
fn home_button(ui: &mut Ui, t: &Theme, selected: bool, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let sel = ui.ctx().animate_bool_with_time(resp.id.with("sel"), selected, 0.15);
    let base = w::mix(t.raised, t.surface_hover, sel);
    let fill = w::mix(base, w::mix(t.surface_hover, t.text, 0.12), hover);
    let color = w::mix(t.text_dim, t.text, sel.max(hover));
    let p = ui.painter();
    p.rect_filled(rect, t.corner_small(), fill);
    let galley = p.layout_no_wrap(format!("{}   {}", icons::HOUSE, t!("Library home")), w::font_semibold(14.0), color);
    p.galley(rect.center() - galley.size() / 2.0, galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// App types the library shows by default. Unknown types count as games.
fn is_game_kind(kind: &str) -> bool {
    matches!(kind, "game" | "demo" | "")
}

/// Soundtracks are Steam "music" apps. The owned app type and the directory
/// the content actually lives in both mark one, so an offline scan without
/// ownership metadata still never launches audio as a game.
fn is_soundtrack_app(ctx: &Ctx, id: AppId) -> bool {
    super::is_soundtrack_app(&ctx.state, &ctx.local, id)
}

/// Explanation shown whenever an audio-only game action is refused.
fn soundtrack_notice() -> String {
    t!("Soundtracks are downloaded in Steam. Aurora only browses their files.").to_string()
}

/// Browse the real audio folder, resolving a common fallback row for owned music.
fn soundtrack_browse_dir(ctx: &Ctx, id: AppId, g: &InstalledGame) -> PathBuf {
    super::music_copy(&ctx.state, &ctx.local, id)
        .map(|copy| copy.install_dir)
        .unwrap_or_else(|| g.install_dir.clone())
}

/// Linux: "Compatibility" in a game's Manage menu, like Steam's Properties >
/// Compatibility: run it with Steam's/the global choice, or force one of the
/// installed Proton builds for this game only. Games with a Linux build also
/// get "Native", the default for them.
#[cfg(not(windows))]
fn proton_submenu(ui: &mut Ui, t: &Theme, ctx: &Ctx, id: AppId) {
    let builds = client::proton_builds();
    // (runs natively without a choice, the Windows build is installed too)
    let native = ctx
        .state
        .apps
        .as_ref()
        .and_then(|a| a.get(&id))
        .zip(ctx.local.games.iter().find(|g| g.app_id == id))
        .and_then(|(o, g)| client::native_build(o, &g.install_dir));
    if builds.is_empty() && native.is_none() {
        return;
    }
    let row = w::submenu_item(ui, t, icons::WINDOWS, t!("Compatibility"));
    SubMenu::new().show(ui, &row, |ui| {
        ui.set_min_width(220.0);
        w::menu_spacing(ui);
        ui.add_space(2.0);
        let heading = if native.is_some() { t!("Run with:") } else { t!("Run with this Proton:") };
        ui.label(w::text(heading, 12.0, t.text_faint));
        ui.add_space(2.0);
        let current = client::app_proton(id);
        let check = |on: bool| if on { icons::CHECK } else { "" };
        let default = match client::default_proton(id) {
            Some(d) => t!("Default ({tool})", tool = d),
            None => t!("Default").to_string(),
        };
        let pick = |ui: &mut Ui, choice: Option<&str>| {
            client::set_app_proton(id, choice.map(String::from));
            ui.close();
        };
        match native {
            Some((by_default, windows)) => {
                // No choice here = whatever runs by default; picking that is
                // the same as clearing the choice.
                let native_on = current.as_deref() == Some(client::NATIVE) || (current.is_none() && by_default);
                if w::menu_item(ui, t, check(native_on), t!("Native (Linux)")).clicked() {
                    pick(ui, (!by_default).then_some(client::NATIVE));
                }
                if !windows {
                    // Only the Linux files are on disk: Proton has nothing to run.
                    return;
                }
                let proton_on = current.as_deref() == Some(client::DEFAULT_PROTON) || (current.is_none() && !by_default);
                if w::menu_item(ui, t, check(proton_on), &default).clicked() {
                    pick(ui, by_default.then_some(client::DEFAULT_PROTON));
                }
            }
            None => {
                if w::menu_item(ui, t, check(current.is_none()), &default).clicked() {
                    pick(ui, None);
                }
            }
        }
        if builds.is_empty() {
            return;
        }
        w::menu_separator(ui, t);
        for (name, display) in &builds {
            let on = current.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(name));
            if w::menu_item(ui, t, check(on), display).clicked() {
                pick(ui, Some(name));
            }
        }
    });
}

/// One collapsible section in the library sidebar (a collection, Favorites,
/// Uncategorized, Installed, etc.).
struct SidebarGroup<'a> {
    key: String,
    label: String,
    collection: Option<usize>,
    games: Vec<&'a Entry<'a>>,
}

#[derive(Clone, Copy)]
enum GroupMenuAct {
    Rename(usize),
    Delete(usize),
    CollapseAll,
    ExpandAll,
}

fn collection_key(c: &Collection) -> String {
    match &c.steam_id {
        Some(id) if !id.is_empty() => format!("col:{id}"),
        _ => format!("col-name:{}", c.name),
    }
}

fn sidebar_group_header(ui: &mut Ui, t: &Theme, title: &str, count: usize, open: bool, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    if hover > 0.0 {
        ui.painter().rect_filled(rect, t.corner_small(), w::mix(Color32::TRANSPARENT, t.surface, hover));
    }
    let caret = if open { icons::CARET_DOWN } else { icons::CARET_RIGHT };
    let caret_color = w::mix(t.text_faint, t.text_dim, hover);
    ui.painter().text(pos2(rect.left() + 10.0, rect.center().y), Align2::CENTER_CENTER, caret, w::font(11.0), caret_color);
    let label_color = w::mix(t.text_dim, t.text, hover);
    let count_text = format!(" · {count}");
    let count_galley = ui.painter().layout_no_wrap(count_text, w::font_semibold(12.0), t.text_faint);
    let text_left = rect.left() + 20.0;
    let max_name_w = (rect.right() - text_left - count_galley.size().x - 6.0).max(24.0);
    let mut name_job = egui::text::LayoutJob::simple_singleline(title.to_owned(), w::font_semibold(12.5), label_color);
    name_job.wrap = egui::text::TextWrapping::truncate_at_width(max_name_w);
    let name_galley = ui.painter().layout_job(name_job);
    let count_x = text_left + name_galley.size().x;
    ui.painter().galley(pos2(text_left, rect.center().y - name_galley.size().y / 2.0), name_galley, label_color);
    ui.painter().galley(pos2(count_x, rect.center().y - count_galley.size().y / 2.0), count_galley, t.text_faint);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn group_context_menu(resp: &egui::Response, collection: Option<usize>, total_groups: usize, out: &mut Option<GroupMenuAct>) {
    if collection.is_none() && total_groups <= 1 {
        return;
    }
    resp.context_menu(|ui| {
        if let Some(i) = collection {
            if ui.button(format!("{}   {}", icons::NOTE, t!("Rename"))).clicked() {
                *out = Some(GroupMenuAct::Rename(i));
                ui.close();
            }
            if ui.button(format!("{}   {}", icons::TRASH, t!("Delete collection"))).clicked() {
                *out = Some(GroupMenuAct::Delete(i));
                ui.close();
            }
            if total_groups > 1 {
                ui.separator();
            }
        }
        if total_groups > 1 {
            if ui.button(t!("Collapse all")).clicked() {
                *out = Some(GroupMenuAct::CollapseAll);
                ui.close();
            }
            if ui.button(t!("Expand all")).clicked() {
                *out = Some(GroupMenuAct::ExpandAll);
                ui.close();
            }
        }
    });
}

/// Paint a 1–4 cover collage for a collection card, like Steam's Your Collections view.
fn paint_collection_collage(ui: &Ui, t: &Theme, rect: Rect, games: &[AppId], radius: CornerRadius) {
    ui.painter().rect_filled(rect, radius, t.raised);
    if games.is_empty() {
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::STACK, w::font(44.0), t.surface_hover);
        return;
    }
    let cells: Vec<Rect> = match games.len() {
        1 => vec![rect],
        2 => {
            let mid = rect.center().x;
            vec![
                Rect::from_min_max(rect.min, pos2(mid, rect.bottom())),
                Rect::from_min_max(pos2(mid, rect.top()), rect.max),
            ]
        }
        _ => {
            let mid_x = rect.center().x;
            let mid_y = rect.center().y;
            vec![
                Rect::from_min_max(rect.min, pos2(mid_x, mid_y)),
                Rect::from_min_max(pos2(mid_x, rect.top()), pos2(rect.right(), mid_y)),
                Rect::from_min_max(pos2(rect.left(), mid_y), pos2(mid_x, rect.bottom())),
                Rect::from_min_max(pos2(mid_x, mid_y), rect.max),
            ]
        }
    };
    for (idx, cell) in cells.into_iter().enumerate() {
        let Some(&id) = games.get(idx).or_else(|| games.first()) else { continue };
        let cell_radius = if games.len() == 1 { radius } else { CornerRadius::ZERO };
        w::paint_cover_first(ui, cell, &[&art::capsule(id), &art::header(id)], cell_radius);
    }
}

/// Compute pixel-aligned widths for the top 4 filter chips (`All`, `Installed`,
/// `★`, `Played`) and the 2 buttons below them (`Filters`, `Collections`) so the
/// seam between `Filters` and `Collections` lines up with the seam between
/// `Installed` and `★`.
fn sidebar_filter_widths(
    top: [f32; 4],
    bottom: Option<[f32; 2]>,
    width: f32,
    gap: f32,
) -> (Option<[f32; 4]>, Option<[f32; 2]>) {
    let top_sum: f32 = top.iter().sum::<f32>() + gap * 3.0;
    if top_sum > width {
        return (None, None);
    }
    let extra = (width - top_sum) / 4.0;
    let mut tw = [top[0] + extra, top[1] + extra, top[2] + extra, top[3] + extra];
    let Some([b0, b1]) = bottom else {
        return (Some(tw), None);
    };
    if b0 + gap + b1 > width {
        return (Some(tw), None);
    }
    let left_span = tw[0] + gap + tw[1];
    let right_span = tw[2] + gap + tw[3];
    let left_min = (top[0] + gap + top[1]).max(b0);
    let right_min = (top[2] + gap + top[3]).max(b1);
    if right_span < right_min && left_span > left_min {
        let shift = (right_min - right_span).min(left_span - left_min);
        tw[0] -= shift * 0.5;
        tw[1] -= shift * 0.5;
        tw[2] += shift * 0.5;
        tw[3] += shift * 0.5;
    } else if left_span < left_min && right_span > right_min {
        let shift = (left_min - left_span).min(right_span - right_min);
        tw[0] += shift * 0.5;
        tw[1] += shift * 0.5;
        tw[2] -= shift * 0.5;
        tw[3] -= shift * 0.5;
    }
    let final_left = tw[0] + gap + tw[1];
    let final_right = tw[2] + gap + tw[3];
    if final_left + 0.5 >= b0 && final_right + 0.5 >= b1 {
        (Some(tw), Some([final_left, final_right]))
    } else {
        (Some(tw), None)
    }
}

/// Chips in rows that fill `width`, like the library's filter chips: each
/// row shares its spare room between its chips.
fn chip_rows(ui: &mut Ui, t: &Theme, labels: &[(String, bool)], width: f32, gap: f32) -> Vec<egui::Response> {
    let widths: Vec<f32> = labels.iter().map(|(l, _)| w::chip_width(ui, l)).collect();
    let mut rows: Vec<std::ops::Range<usize>> = Vec::new();
    let (mut start, mut used) = (0, 0.0);
    for (i, cw) in widths.iter().enumerate() {
        if i > start && used + gap + cw > width {
            rows.push(start..i);
            start = i;
            used = *cw;
        } else {
            used += if i > start { gap + cw } else { *cw };
        }
    }
    if start < labels.len() {
        rows.push(start..labels.len());
    }
    let mut out = Vec::with_capacity(labels.len());
    for row in rows {
        let natural: f32 = widths[row.clone()].iter().sum::<f32>() + gap * (row.len() - 1) as f32;
        let extra = ((width - natural) / row.len() as f32).max(0.0);
        ui.horizontal(|ui| {
            for i in row {
                out.push(w::wide_chip(ui, t, &labels[i].0, labels[i].1, widths[i] + extra));
            }
        });
    }
    out
}

/// `s` cut to `max` characters, with an ellipsis.
fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}


fn paint_featured_pane(ui: &Ui, t: &Theme, rect: Rect, radius: u8) {
    ui.painter_at(rect).rect_filled(rect, CornerRadius { nw: 0, ne: 0, sw: radius, se: radius }, t.raised.gamma_multiply(225.0 / 255.0));
    ui.painter_at(rect).hline(rect.x_range(), rect.top(), Stroke::new(1.0, t.text.gamma_multiply(24.0 / 255.0)));
}

fn paint_featured_playtime(ui: &mut Ui, t: &Theme, bar_rect: Rect, btn_rect: Rect, played_str: &str, recent: Option<&str>) {
    let text_x = btn_rect.right() + 14.0;
    let text_w = (bar_rect.right() - text_x - 10.0).max(0.0);
    if text_w < 24.0 { return; }
    let info_rect = Rect::from_min_max(pos2(text_x, bar_rect.top() + 14.0), pos2(text_x + text_w, bar_rect.bottom() - 10.0));
    let mut info_ui = ui.new_child(egui::UiBuilder::new().max_rect(info_rect).layout(Layout::top_down(Align::Min)));
    info_ui.set_clip_rect(ui.clip_rect().intersect(info_rect));
    info_ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
    info_ui.spacing_mut().item_spacing.y = 2.0;
    info_ui.label(w::text_semibold(t!("TIME PLAYED").to_uppercase(), 10.5, t.text_dim));
    if let Some(recent) = recent { info_ui.label(w::text(recent, 12.0, t.text_dim)); }
    info_ui.label(w::text(format!("Total: {played_str}"), 12.0, t.text));
}

/// Draw a game capsule or banner card with an explicit `card_radius` (e.g. `0` for sharp Steam corners).
fn themed_game_tile(
    ui: &mut Ui,
    t: &Theme,
    url: &str,
    fallback_url: &str,
    title: &str,
    installed: bool,
    size: egui::Vec2,
    card_radius: u8,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let r = CornerRadius::same(card_radius);
    let img = rect.expand(hover * 2.5);
    // Subtle resting drop shadow + deeper hover shadow, like Steam's capsules.
    ui.painter().rect_filled(img.translate(vec2(0.0, 3.0 + 4.0 * hover)), r, Color32::from_black_alpha((55.0 + 60.0 * hover) as u8));
    if !w::paint_cover_first(ui, img, &[url, fallback_url], r) {
        w::placeholder(ui, t, img, title, r);
    }
    if !installed {
        ui.painter().rect_filled(img, r, Color32::from_black_alpha(55));
    }
    if hover > 0.01 {
        ui.painter().rect_stroke(img, r, Stroke::new(1.5, t.accent.gamma_multiply(hover)), egui::StrokeKind::Outside);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// Account history may arrive after the local library, or contain only part of it.
// Keep both sources, one card per app, ordered by the freshest known play time.
fn merge_recent_games(
    account: impl IntoIterator<Item = (AppId, String, u64)>,
    local: impl IntoIterator<Item = (AppId, String, u64)>,
) -> Vec<(AppId, String, u64)> {
    sort::select_recently_played(account, local, None)
}

fn playtime_unix_now() -> Option<u64> {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn valid_playtime_date(played: Option<u64>, now: Option<u64>) -> Option<u64> {
    let now = now?;
    played.filter(|&played| played > 0 && played <= now)
}

fn personal_recent_rows(state: &client::State) -> Option<&[model::PlayerGame]> {
    let owner = crate::offline_ui::session_owner(state)?;
    state.player_games.get(&owner)?.as_ref().ok().map(Vec::as_slice)
}

use crate::bigpicture::steam_ui::detail::local_activity_time_checked as local_playtime_timestamp;

fn themed_recent_games(ctx: &Ctx) -> Vec<(AppId, String, u64)> {
    let now = playtime_unix_now();
    let account = personal_recent_rows(ctx.state).into_iter().flatten()
        .filter_map(|g| Some((g.app_id, g.name.clone(), valid_playtime_date(g.last_played, now)?)));
    let local = crate::offline_ui::personal_games(ctx.state, ctx.local).iter()
        .filter_map(|g| Some((g.app_id, g.name.clone(), valid_playtime_date(g.last_played, now)?)));
    merge_recent_games(account, local)
}

const PLAYTIME_TWO_WEEKS: u64 = 14 * 86_400;
// The account cache retains successful historical rows offline but carries no freshness.
const RECENT_HISTORY_MAX_AGE: u64 = 30 * 60;

#[derive(Clone, Copy, PartialEq, Eq)]
struct RecentHistoryScope {
    owner: SteamId,
    login: u64,
    attempt: Option<u64>,
    floor: u64,
}

impl RecentHistoryScope {
    fn current(state: &client::State) -> Option<Self> {
        let owner = crate::offline_ui::session_owner(state)?;
        state.online().then_some(Self {
            owner, login: state.launch_epoch, attempt: state.connection_attempt,
            floor: state.connection_attempt_floor,
        })
    }
}

struct RecentHistoryRead {
    scope: RecentHistoryScope,
    observed_at: std::time::Instant,
    observed_unix: u64,
}

impl RecentHistoryRead {
    fn observe(state: &client::State) -> Option<Self> {
        Some(Self {
            scope: RecentHistoryScope::current(state)?,
            observed_at: std::time::Instant::now(),
            observed_unix: playtime_unix_now()?,
        })
    }

    fn window(&self, state: &client::State, id: AppId) -> Option<(u64, u64)> {
        if RecentHistoryScope::current(state) != Some(self.scope) { return None; }
        recent_playtime_window_at(personal_recent_rows(state)?, id,
            self.observed_unix, playtime_unix_now()?,
            std::time::Instant::now().checked_duration_since(self.observed_at)?.as_secs())
    }
}

fn recent_playtime_window_at(rows: &[model::PlayerGame], id: AppId, observed: u64,
    now: u64, elapsed: u64) -> Option<(u64, u64)> {
    let age = now.checked_sub(observed)?;
    if id == 0 || age >= RECENT_HISTORY_MAX_AGE || elapsed >= RECENT_HISTORY_MAX_AGE
        || age.abs_diff(elapsed) > 2
    {
        return None;
    }
    let row = crate::offline_ui::unique_player_game(rows, id)?;
    if row.playtime_2weeks == 0 { return None; }
    // A positive aggregate can be supplied without a last-played stamp. If
    // there is a stamp, an impossible/stale one cannot corroborate the row.
    if let Some(last) = row.last_played
        && (valid_playtime_date(Some(last), Some(observed)).is_none()
            || now - last >= PLAYTIME_TWO_WEEKS)
    {
        return None;
    }
    let receipt_remaining = RECENT_HISTORY_MAX_AGE - age.max(elapsed);
    let interval_remaining = row.last_played.map_or(receipt_remaining, |last| PLAYTIME_TWO_WEEKS - (now - last));
    Some((row.playtime_2weeks, receipt_remaining.min(interval_remaining)))
}

impl Library {
    pub(crate) fn recent_playtime_label(&self, ui: &egui::Context, state: &client::State, id: AppId) -> Option<String> {
        let (minutes, remaining) = self.recent_history_read.as_ref()?.window(state, id)?;
        // Expire even if the currently visible UI would otherwise remain idle.
        ui.request_repaint_after(std::time::Duration::from_millis(remaining.saturating_mul(1000).saturating_sub(950).max(50)));
        Some(t!("{time} past 2 weeks", time = ui::playtime(minutes)).to_string())
    }
}

fn local_playtime_days_ago(played: u64, now: u64, local: impl Fn(u64) -> Option<u64>) -> Option<u64> {
    valid_playtime_date(Some(played), Some(now))?;
    (local(now)? / 86_400).checked_sub(local(played)? / 86_400)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PlayedGroup {
    Recent,
    Month(std::cmp::Reverse<(i64, u32)>),
    Never,
    Unknown,
}

fn played_group(time: Option<u64>, never: bool, now: Option<u64>,
    local: impl Fn(u64) -> Option<u64>) -> PlayedGroup {
    match valid_playtime_date(time, now) {
        None if never && time.is_none() => PlayedGroup::Never,
        None => PlayedGroup::Unknown,
        Some(time) if now.is_some_and(|now| now - time < PLAYTIME_TWO_WEEKS) => PlayedGroup::Recent,
        Some(time) => {
            let (year, month, _) = ui::calendar_date(local(time).unwrap_or(time));
            PlayedGroup::Month(std::cmp::Reverse((year, month)))
        }
    }
}

impl PlayedGroup {
    fn label(self, current_year: Option<i64>) -> String {
        match self {
            Self::Recent => t!("Recent").to_string(),
            Self::Never => t!("Never played").to_string(),
            Self::Unknown => t!("Unknown").to_string(),
            Self::Month(std::cmp::Reverse((year, month))) => {
                let months = [t!("January"), t!("February"), t!("March"), t!("April"), t!("May"), t!("June"), t!("July"), t!("August"), t!("September"), t!("October"), t!("November"), t!("December")];
                let name = months[(month - 1) as usize];
                if Some(year) == current_year { name.to_string() } else { format!("{name} {year}") }
            }
        }
    }
}

// The header arrows page the actual scroll area rather than dropping excess cards.
fn themed_shelf_header(ui: &mut Ui, t: &Theme, title: &str, line: bool, on_hide: Option<&mut bool>) -> f32 {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let g = ui.painter().layout_no_wrap(i18n::tr_dyn(title), w::font(16.0), t.text);
    let end = r.left() + g.size().x;
    ui.painter().galley(r.left_center() - vec2(0.0, g.size().y * 0.5), g, t.text);
    let mut right_edge = r.right() - 80.0;
    if let Some(hide) = on_hide {
        let hide_label = t!("Hide");
        let hg = ui.painter().layout_no_wrap(hide_label.to_string(), w::font(12.5), t.text_faint);
        let hw = hg.size().x;
        let hide_rect = Rect::from_min_size(pos2(r.right() - 78.0 - hw, r.top()), vec2(hw, 24.0));
        let resp = ui.interact(hide_rect, ui.scope_id().with((title, "hide")), Sense::click());
        let fg = if resp.hovered() { t.text } else { t.text_faint };
        let hg = ui.painter().layout_no_wrap(hide_label.to_string(), w::font(12.5), fg);
        let text_pos = pos2(hide_rect.left(), hide_rect.center().y - hg.size().y * 0.5);
        ui.painter().galley(text_pos, hg, fg);
        if resp.hovered() {
            ui.painter().hline(hide_rect.x_range(), hide_rect.bottom() - 3.0, Stroke::new(1.0, fg));
        }
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            *hide = true;
        }
        right_edge = hide_rect.left() - 16.0;
    }
    if line {
        ui.painter().hline((end + 20.0)..=right_edge.max(end + 20.0), r.center().y,
            Stroke::new(6.0, t.surface_hover));
    }
    let mut delta = 0.0;
    for (i, sign) in [-1.0, 1.0].into_iter().enumerate() {
        let rect = Rect::from_min_size(pos2(r.right() - 64.0 + i as f32 * 36.0, r.top()), vec2(28.0, 24.0));
        let resp = ui.interact(rect, ui.scope_id().with((title, "page", i)), Sense::click());
        let fg = if resp.hovered() { t.text } else { t.text_faint };
        let c = rect.center();
        let dx = -sign * 4.0;
        ui.painter().add(egui::Shape::line(vec![c + vec2(dx, -8.0), c - vec2(dx, 0.0), c + vec2(dx, 8.0)], Stroke::new(1.5, fg)));
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            delta = sign * (r.width() * 0.8);
        }
    }
    delta
}

fn themed_shelf_scroll(ui: &Ui, salt: &str, delta: f32) -> egui::ScrollArea {
    let mut scroll = egui::ScrollArea::horizontal().id_salt(salt).auto_shrink([false, true])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
    if delta != 0.0 {
        let offset = egui::scroll_area::State::load(ui.ctx(), ui.make_persistent_id(salt))
            .map(|s| s.clamped_offset().x).unwrap_or(0.0);
        scroll = scroll.horizontal_scroll_offset((offset + delta).max(0.0));
    }
    scroll
}

impl Library {
    /// Steam's "Shared from your Steam Family member" line under the play bar,
    /// with "Change preferred copy" when more than one member owns the game.
    /// Drawn from theme tokens only, so it fits every theme.
    fn family_line(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId) {
        if !ctx.state.online() {
            return;
        }
        let Some(status) = ctx.state.family.as_ref() else {
            self.load_family(ctx);
            return;
        };
        let family = match status {
            Ok(status) => match status.family.as_ref() {
                Some(family) if family.shared_available => family,
                None => return,
                _ => {
                    self.family_retry(ui, t, ctx);
                    return;
                }
            },
            Err(_) => {
                self.family_retry(ui, t, ctx);
                return;
            }
        };
        let me = ctx.state.steam_id;
        let copy = family.active_copy(id);
        let copies = family.copies(id, me).len();
        if copies == 0 || (copy == Some(me) && copies == 1) {
            return;
        }
        let mut open = false;
        egui::Frame::new().outer_margin(Margin { left: 24, right: 24, top: 0, bottom: 10 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(copy) = copy {
                    let p = ctx.state.persona(copy);
                    let lead = if copy == me { t!("Using your own copy") } else { t!("Shared from your Steam Family member") };
                    ui.label(w::text(lead, 14.0, t.text_dim));
                    ui.add_space(4.0);
                    // Avatar, name and status open the member's profile.
                    let hover_id = ui.scope_id().with(("family-member", copy));
                    let hovered = ui.ctx().data(|d| d.get_temp::<bool>(hover_id)).unwrap_or(false);
                    let member = ui
                        .scope(|ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 28.0, Some(crate::shell::status_color(t, &p)));
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    let name = if p.name.is_empty() { copy.to_string() } else { p.name.clone() };
                                    let color = crate::shell::status_color(t, &p);
                                    let name_color = if hovered { w::mix(color, t.text, 0.5) } else { color };
                                    let mut job = egui::text::LayoutJob::simple_singleline(name, w::font(13.5), name_color);
                                    if hovered {
                                        job.sections[0].format.underline = Stroke::new(1.0, name_color);
                                    }
                                    ui.label(job);
                                    ui.label(w::text(crate::shell::status_text(ctx.state, &p), 11.5, color));
                                });
                            });
                        })
                        .response
                        .interact(Sense::click());
                    ui.ctx().data_mut(|d| d.insert_temp(hover_id, member.hovered()));
                    if member.on_hover_text(t!("View profile")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ctx.navigate("profile", Some(copy.to_string()));
                    }
                } else {
                    ui.label(w::text(t!("Steam Family"), 14.0, t.text_dim));
                }
                if copies > 1 && self.pending_preferred_copy.is_none() {
                    ui.add_space(24.0);
                    let r = ui.add(egui::Label::new(w::text(t!("Change preferred copy"), 13.5, t.accent)).sense(Sense::click()));
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        open = true;
                    }
                }
            });
        });
        if open {
            self.preferred_copy = Some((id, copy));
        }
        if self.preferred_copy.is_some_and(|(app_id, _)| app_id == id) {
            self.preferred_copy_dialog(ui, t, ctx);
        } else {
            self.preferred_copy = None;
        }
    }

    /// Steam's "Change Preferred Copy": every family copy of the game with its DLC.
    fn preferred_copy_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some((app_id, mut pick)) = self.preferred_copy else { return };
        let Some(family) = ctx.state.family.as_ref().and_then(|s| s.as_ref().ok()).and_then(|s| s.family.as_ref()) else {
            self.preferred_copy = None;
            return;
        };
        let me = ctx.state.steam_id;
        let current = family.preferred_copy(app_id);
        let owners = family.copies(app_id, me);
        if owners.len() < 2 {
            self.preferred_copy = None;
            return;
        }
        pick = pick.filter(|owner| owners.contains(owner));
        let pending = self.pending_preferred_copy.is_some();
        // DLC every copy has, which doesn't decide anything.
        let common = family.shared_dlc.iter().filter(|d| d.parent == app_id && owners.iter().all(|o| d.owners.contains(o))).count();
        let (family_id, mut done) = (family.id, None::<bool>);
        let mut profile: Option<SteamId> = None;
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            done = Some(false);
        }
        ui::widgets::modal(ui.ctx(), egui::Id::unique(("preferred-copy", app_id))).show(ui.ctx(), |ui| {
            ui.set_width(600.0);
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("Change Preferred Copy"), 20.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                        done = Some(false);
                    }
                });
            });
            ui.add(egui::Label::new(w::text(t!("Select your preferred copy of this game."), 14.0, t.text_dim)).wrap());
            ui.add_space(10.0);
            egui::ScrollArea::vertical().max_height(460.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                for &owner in &owners {
                    let p = ctx.state.persona(owner);
                    let dlc = family.dlc_of(app_id, owner);
                    let selected = pick == Some(owner);
                    let frame = egui::Frame::new()
                        .fill(if selected { t.surface_hover } else { t.raised })
                        .stroke(if selected { Stroke::new(1.0, t.accent) } else { Stroke::NONE })
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::same(10));
                    let resp = frame
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 32.0, Some(crate::shell::status_color(t, &p)));
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    let name = if p.name.is_empty() { owner.to_string() } else { p.name.clone() };
                                    let r = ui.add(egui::Label::new(w::text(name, 14.0, crate::shell::status_color(t, &p))).sense(Sense::click()));
                                    if r.on_hover_text(t!("View profile")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                        profile = Some(owner);
                                    }
                                    ui.label(w::text(crate::shell::status_text(ctx.state, &p), 12.0, crate::shell::status_color(t, &p)));
                                });
                                if current == Some(owner) {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(w::text(icons::STAR, 13.0, t.accent));
                                        ui.label(w::text_semibold(t!("PREFERRED COPY"), 11.5, t.accent));
                                    });
                                }
                            });
                            ui.indent(("dlc", owner), |ui| {
                                ui.add_space(4.0);
                                if dlc.is_empty() && family.shared_dlc_complete {
                                    ui.label(w::text(t!("Base game only"), 14.0, t.text));
                                }
                                for d in dlc.iter().take(2) {
                                    ui.horizontal(|ui| {
                                        let (r, _) = ui.allocate_exact_size(vec2(64.0, 30.0), Sense::hover());
                                        if !w::paint_cover_first(ui, r, &[&art::header(d.app_id)], CornerRadius::same(2)) {
                                            ui.painter().rect_filled(r, CornerRadius::same(2), t.surface);
                                        }
                                        ui.label(w::text(&d.name, 12.5, t.text_dim));
                                    });
                                }
                                if dlc.len() > 2 {
                                    ui.label(w::text(t!("+{n} more", n = dlc.len() - 2), 14.0, t.text_dim));
                                }
                            });
                        })
                        .response
                        .interact(Sense::click());
                    if !pending && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        pick = Some(owner);
                    }
                }
            });
            ui.add_space(8.0);
            if family.shared_dlc_complete {
                ui.label(w::text(t!("+ {n} DLC in common to all copies in the Steam Family", n = common), 13.0, t.text_dim));
            } else {
                ui.label(w::text(t!("Some DLC details are unavailable."), 13.0, t.text_dim));
            }
            if pending {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(w::text(t!("Updating Steam Family…"), 13.0, t.text_dim));
                });
            }
            ui.add_space(12.0);
            ui.columns(2, |cols| {
                cols[0].add_enabled_ui(pick.is_some() && !pending, |ui| {
                    if w::button(ui, t, None, t!("Confirm"), w::Kind::Primary, w::Size::Md).clicked() {
                        done = Some(true);
                    }
                });
                if w::button(&mut cols[1], t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    done = Some(false);
                }
            });
        });
        if let Some(id) = profile {
            self.preferred_copy = None;
            ctx.navigate("profile", Some(id.to_string()));
            return;
        }
        match done {
            Some(true) => {
                if let Some(lender) = pick.filter(|_| pick != current && !pending) {
                    let request_id = self.next_preferred_copy_id();
                    self.pending_preferred_copy = Some(request_id);
                    self.preferred_copy = Some((app_id, pick));
                    ctx.send(Command::SetPreferredLender { request_id, family_id, app_id, lender });
                } else if !pending {
                    self.preferred_copy = None;
                }
            }
            Some(false) => self.preferred_copy = None,
            None => self.preferred_copy = Some((app_id, pick)),
        }
    }

    fn retire_family_requests(&mut self) {
        self.family_loading = false;
        self.preferred_copy = None;
        self.pending_preferred_copy = None;
    }

    // Big Picture reserves the high bit. Never reset on a link change.
    fn next_preferred_copy_id(&mut self) -> u64 {
        self.preferred_copy_request_id = (self.preferred_copy_request_id.wrapping_add(1) & (u64::MAX >> 1)).max(1);
        self.preferred_copy_request_id
    }

    fn load_family(&mut self, ctx: &Ctx) {
        if !self.family_loading {
            self.family_loading = true;
            ctx.send(Command::LoadFamily { language: i18n::language().steam_name().to_string() });
        }
    }

    fn family_retry(&mut self, ui: &mut Ui, t: &Theme, ctx: &Ctx) {
        egui::Frame::new().outer_margin(Margin::symmetric(24, 0)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(w::text(t!("Steam Family details are unavailable."), 14.0, t.text_dim));
                if self.family_loading {
                    ui.spinner();
                } else if w::button(ui, t, None, t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    self.load_family(ctx);
                }
            });
        });
    }
}

#[test]
fn w38_language_projection_keeps_other_fields_and_never_serializes_another_accounts_choice() {
    let mut lib = Library::default();
    lib.set_game_language(42, "english");
    lib.set_game_branch(42, "stable".to_owned());
    lib.replace_game_language_projection(BTreeMap::from([(42, "japanese".to_owned()), (43, "french".to_owned())]));
    assert_eq!(lib.game_manage_snapshot(42).language, "japanese");
    lib.project_game_language(42, "schinese".to_owned());
    let old: Saved = serde_json::from_str(&lib.save().unwrap()).unwrap();
    assert_eq!(old.games[&42].language, "english");
    assert!(old.games[&43].language.is_empty());
    lib.replace_game_language_projection(BTreeMap::from([(42, "".to_owned())]));
    assert_eq!(lib.game_manage_snapshot(42).language, "");
    assert_eq!(lib.game_manage_snapshot(42).branch, "stable");
    assert!(lib.game_manage_snapshot(43).language.is_empty());
    lib.replace_game_language_projection(BTreeMap::new());
    assert_eq!(lib.game_manage_snapshot(42).language, "english");
}

impl crate::theme_renderer::LibraryHost for Library {
    fn is_detail_open(&self) -> bool {
        self.custom_selected.is_some()
            || self.plugin_selected.is_some()
            || self.selected.is_some()
            || self.collections_view.is_some()
            || self.news_view
            || self.hidden_only
            || self.soundtracks_only
    }

    fn is_collections_open(&self) -> bool {
        self.collections_view.is_some()
    }

    fn whats_new_enabled(&self) -> bool {
        Library::whats_new_enabled(self)
    }

    fn render_detail(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        match (self.collections_view, self.custom_selected, self.plugin_selected, self.selected) {
            (Some(CollectionsView::Overview), _, _, _) => self.collections_overview(ui, t, ctx),
            (Some(CollectionsView::Detail(i)), _, _, _) => self.collection_detail(i, ui, t, ctx),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            (Some(CollectionsView::Device(group)), _, _, _) => self.device_page(ui, t, ctx, group),
            (None, Some(i), _, _) => self.custom_page(i, ui, t, ctx),
            (None, None, Some(key), _) => self.plugin_shortcut_page(key, ui, t, ctx),
            (None, None, None, Some(id)) => self.game_page(id, ui, t, ctx),
            (None, None, None, None) if self.news_view => self.news_feed_page(ui, t, ctx),
            (None, None, None, None) if self.hidden_only => self.hidden_games_page(ui, t, ctx),
            (None, None, None, None) if self.soundtracks_only => self.soundtracks_page(ui, t, ctx),
            (None, None, None, None) => {}
        }
    }

    fn handle_library_action(&mut self, action: &str, ctx: &mut Ctx) {
        if action == "navigate:library" {
            self.return_home();
        } else if action == "library:collections" {
            self.toggle_collections_overview();
        } else if action == "add_game" {
            self.editing_shortcut = None;
            self.adding = Some(CustomGame::default());
        } else if let Some(rest) = action.strip_prefix("navigate:") {
            if let Some((page, arg)) = rest.split_once(':') {
                ctx.navigate(page, Some(arg.into()));
            } else {
                ctx.navigate(rest, None);
            }
        } else if let Some(url) = action.strip_prefix("open_url:") {
            crate::links::open_http(url);
        }
    }

    fn render_action_popup(&mut self, _ui: &mut Ui, _t: &Theme, _response: &egui::Response, _action: &str) {}

    fn render_search(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        placeholder: Option<&str>,
        show_filter_button: bool,
        style: &themes::NodeStyle,
    ) {
        let h = match style.height {
            Some(themes::SizeVal::Px(px)) => px,
            _ => 32.0,
        };
        let bg = style.bg.map(|c| c.resolve(t)).unwrap_or(t.chrome);
        let radius = CornerRadius::same(style.radius.unwrap_or(2));
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
        ui.painter().rect_filled(rect, radius, bg);
        ui.painter().text(pos2(rect.left() + 13.0, rect.center().y), Align2::CENTER_CENTER,
            icons::SEARCH, w::font(16.0), t.text_faint);
        let button_w = if show_filter_button { 30.0 } else { 0.0 };
        let input = Rect::from_min_max(rect.min + vec2(26.0, 5.0), rect.max - vec2(button_w + 4.0, 3.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(input));
        child.add(egui::TextEdit::singleline(&mut self.search)
            .hint_text(w::text(i18n::tr_dyn(placeholder.unwrap_or("Search")), 13.0, t.text_faint))
            .font(w::font(13.0)).frame(egui::Frame::NONE).desired_width(input.width()))
            .with_edit_menu();
        if show_filter_button {
            let frect = Rect::from_min_size(pos2(rect.right() - button_w, rect.top()), vec2(button_w, h));
            let fresp = ui.interact(frect, ui.scope_id().with("library-filters"), Sense::click());
            let fg = if self.adv.count() > 0 { t.accent } else if fresp.hovered() { t.text } else { t.text_dim };
            // Steam's filter is three narrowing horizontal rules, inset in the search field.
            for (dy, width) in [(-5.0, 18.0), (0.0, 12.0), (5.0, 6.0)] {
                let c = frect.center() + vec2(0.0, dy);
                ui.painter().line_segment([c - vec2(width * 0.5, 0.0), c + vec2(width * 0.5, 0.0)], Stroke::new(2.0, fg));
            }
            let fresp = fresp.on_hover_text(t!("Filters")).on_hover_cursor(egui::CursorIcon::PointingHand);
            egui::Popup::from_toggle_button_response(&fresp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .width(720.0).show(|ui| self.adv_panel(ui, t, ctx));
        }
    }

    fn render_filters(&mut self, ui: &mut Ui, t: &Theme, _ctx: &mut Ctx, variant: &str, _style: &themes::NodeStyle) {
        let avail_w = ui.available_width();
        match variant {
            "dropdown_icons" => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let current_label = match self.filter {
                        Filter::All => t!("Games and Software").to_string(),
                        Filter::Installed => t!("Installed").to_string(),
                        Filter::Playing => t!("Played").to_string(),
                        Filter::Favorites => t!("Favorites").to_string(),
                        Filter::Collection(i) => self.collections.get(i).map(|c| c.name.clone()).unwrap_or_else(|| t!("Collection").to_string()),
                    };
                    let drop_w = (avail_w - 56.0).max(80.0);
                    let (drect, dresp) = ui.allocate_exact_size(vec2(drop_w, 32.0), Sense::click());
                    let dhover = ui.ctx().animate_bool_with_time(dresp.id, dresp.hovered(), 0.08);
                    ui.painter().rect_filled(drect, CornerRadius::same(2), w::mix(t.chrome, t.surface_hover, dhover * 0.5));
                    let txt = short(&current_label, 24);
                    ui.painter().text(drect.right_center() - vec2(10.0, 0.0), Align2::CENTER_CENTER,
                        icons::CARET_DOWN, w::font(11.0), t.text_dim);
                    ui.painter().text(
                        pos2(drect.left() + 8.0, drect.center().y),
                        Align2::LEFT_CENTER,
                        txt,
                        w::font(12.5),
                        w::mix(t.text_dim, t.text, dhover),
                    );
                    let dresp = dresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    egui::Popup::menu(&dresp).width(200.0).show(|ui| {
                        if w::menu_item(ui, t, icons::BOOKS, t!("Games and Software")).clicked() {
                            self.filter = Filter::All;
                        }
                        if w::menu_item(ui, t, icons::STAR, t!("Favorites")).clicked() {
                            self.filter = Filter::Favorites;
                        }
                        for (i, c) in self.collections.iter().enumerate() {
                            if w::menu_item(ui, t, icons::STACK, &c.name).clicked() {
                                self.filter = Filter::Collection(i);
                            }
                        }
                    });

                    let installed_on = self.filter == Filter::Installed;
                    let recent_on = self.recent_order;
                    let circle_toggle = |ui: &mut Ui, icon: &str, tip: &str, active: bool| -> bool {
                        let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                        let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.08);
                        let fg = if active { t.accent } else { w::mix(t.text_dim, t.text, h) };
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, w::font(11.5), fg);
                        resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                    };
                    if circle_toggle(ui, icons::PLAY, t!("Ready to play"), installed_on) {
                        self.filter = if installed_on { Filter::All } else { Filter::Installed };
                    }
                    // Like Steam: sorts the list by recent activity; the filter stays.
                    if circle_toggle(ui, icons::CLOCK, t!("Sort by recent activity"), recent_on) {
                        self.recent_order = !recent_on;
                    }
                });
            }
            "minimal" => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (f, label) in [(Filter::All, t!("All")), (Filter::Installed, t!("Installed")), (Filter::Favorites, icons::STAR)] {
                        let sel = self.filter == f;
                        let r = ui.add(egui::Label::new(w::text_medium(label, 12.0, if sel { t.accent } else { t.text_dim })).sense(Sense::click()));
                        if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.filter = f;
                        }
                    }
                });
            }
            _ => {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for (f, label) in [(Filter::All, t!("All")), (Filter::Installed, t!("Installed")), (Filter::Favorites, icons::STAR), (Filter::Playing, t!("Played"))] {
                        if w::chip(ui, t, label, self.filter == f).clicked() {
                            self.filter = f;
                        }
                    }
                });
            }
        }
    }

    fn render_list(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        row_height: f32,
        group_by: themes::LibraryGrouping,
        icon_size: f32,
        group_headers: bool,
        show_counts: bool,
        style: &themes::NodeStyle,
    ) {
        if self.hide_collections && matches!(self.filter, Filter::Collection(_)) {
            self.filter = Filter::All;
        }
        let group_by = if self.recent_order { themes::LibraryGrouping::LastPlayed } else { group_by };
        let items = self.filtered(ctx);
        let searching = !self.search.trim().is_empty();
        let shortcuts = self.matching_shortcuts();
        let plugin_shortcuts = self.matching_plugin_shortcuts();
        let groups = self.sidebar_groups(&items, ctx, group_by, t!("All games"), !self.hide_collections && group_headers);
        let mut all_keys: Vec<String> = groups.iter().map(|g| g.key.clone()).collect();
        if !shortcuts.is_empty() || !plugin_shortcuts.is_empty() {
            all_keys.push("sys:non_steam".into());
        }
        let total_groups = all_keys.len();
        let mut group_act: Option<GroupMenuAct> = None;
        let mut drop_add: Option<(usize, AppId)> = None;

        if ctx.state.apps.is_none() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(11.0).color(t.accent));
                ui.label(w::text(t!("Loading owned games…"), 11.5, t.text_faint));
            });
        }

        let fs = style.font_size.unwrap_or(12.5);
        let row_h = row_height.clamp(20.0, 48.0);
        let ic_sz = icon_size.clamp(14.0, (row_h - 4.0).max(14.0));
        // Optional row styling; unset fields keep the default tinted look.
        let row_radius = CornerRadius::same(style.radius.unwrap_or(2));
        let sel_bg = style.active_bg.map(|c| c.resolve(t)).unwrap_or(t.accent.gamma_multiply(0.22));
        let sel_fg = style.active_color.map(|c| c.resolve(t));
        let hover_bg = style.hover_bg.map(|c| c.resolve(t));

        egui::ScrollArea::vertical().id_salt("lib-side-themed").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for group in groups {
                if group_headers {
                    let mut open = self.is_group_open(ui, &group.key, searching);
                    let (hrect, hresp) = ui.allocate_exact_size(vec2(ui.available_width() - 4.0, 24.0), Sense::click());
                    let hhover = ui.ctx().animate_bool_with_time(hresp.id, hresp.hovered(), 0.08);
                    let hresp = hresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    let drop_hover = if let Some(col_idx) = group.collection {
                        let (dh, dropped) = self.check_drop_on_rect(ui, hrect);
                        if let Some(app_id) = dropped {
                            drop_add = Some((col_idx, app_id));
                        }
                        dh
                    } else {
                        false
                    };
                    if hresp.clicked() {
                        self.toggle_group(ui, &group.key, searching);
                        open = !open;
                    }
                    group_context_menu(&hresp, group.collection, total_groups, &mut group_act);
                    let bg = if drop_hover {
                        t.accent.gamma_multiply(0.25)
                    } else {
                        w::mix(t.raised.gamma_multiply(0.45), t.surface_hover.gamma_multiply(0.55), hhover)
                    };
                    ui.painter().rect_filled(hrect, CornerRadius::ZERO, bg);
                    if drop_hover {
                        ui.painter().rect_stroke(hrect, CornerRadius::ZERO, Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
                    }
                    let mark = if open { "−" } else { "+" };
                    let count_suffix = if show_counts { format!(" ({})", group.games.len()) } else { String::new() };
                    let count_galley = ui.painter().layout_no_wrap(count_suffix, w::font(11.5), t.text_faint);
                    let label_x = hrect.left() + 4.0;
                    let max_title_w = (hrect.right() - label_x - count_galley.size().x - 6.0).max(24.0);
                    let title_color = w::mix(t.text_dim, t.text, hhover);
                    let mut title_job = egui::text::LayoutJob::simple_singleline(format!("{mark} {}", group.label.to_uppercase()), w::font(11.5), title_color);
                    title_job.wrap = egui::text::TextWrapping::truncate_at_width(max_title_w);
                    let title_galley = ui.painter().layout_job(title_job);
                    let count_x = label_x + title_galley.size().x;
                    ui.painter().galley(pos2(label_x, hrect.center().y - title_galley.size().y * 0.5), title_galley, title_color);
                    ui.painter().galley(pos2(count_x, hrect.center().y - count_galley.size().y * 0.5), count_galley, t.text_faint);
                    if !open {
                        ui.add_space(2.0);
                        continue;
                    }
                }
                if group.games.is_empty() && group.collection.is_some() {
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        ui.label(w::text(t!("Empty collection"), 11.5, t.text_faint));
                    });
                    ui.add_space(6.0);
                    continue;
                }
                ui.push_id(&group.key, |ui| {
                    for e in group.games {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width() - 4.0, row_h), Sense::click_and_drag());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let sel = self.selected == Some(e.app_id);
                        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.08);
                        if sel {
                            ui.painter().rect_filled(rect, row_radius, sel_bg);
                        } else if hover > 0.0 {
                            let fill = hover_bg.map(|c| c.gamma_multiply(hover)).unwrap_or(t.surface_hover.gamma_multiply(hover * 0.75));
                            ui.painter().rect_filled(rect, row_radius, fill);
                        }
                        let icon = Rect::from_min_size(pos2(rect.left() + 18.0, rect.center().y - ic_sz * 0.5), vec2(ic_sz, ic_sz));
                        let url = e.owned.and_then(|o| o.icon.as_deref()).map(|h| art::icon(e.app_id, h));
                        let header = art::header(e.app_id);
                        let urls: Vec<&str> = url.as_deref().into_iter().chain([header.as_str()]).collect();
                        if !w::paint_cover_first(ui, icon, &urls, CornerRadius::same(2)) {
                            ui.painter().rect_filled(icon, CornerRadius::same(2), t.surface_hover);
                        }
                        let setup = setup_state(ctx, e.app_id, e.installed.is_some());
                        let busy = matches!(setup, Setup::Downloading(_) | Setup::Queued);
                        let color = if let Some(fg) = sel_fg.filter(|_| sel) {
                            fg
                        } else if busy {
                            t.accent
                        } else if sel || e.installed.is_some() {
                            t.text
                        } else {
                            t.text_dim
                        };
                        let mut job = egui::text::LayoutJob::simple_singleline(e.name.to_string(), w::font(fs), color);
                        job.wrap = egui::text::TextWrapping::truncate_at_width((rect.right() - icon.right() - 11.0).max(40.0));
                        let galley = ui.painter().layout_job(job);
                        ui.painter().galley(pos2(icon.right() + 7.0, rect.center().y - galley.size().y * 0.5), galley, color);
                        if ctx.state.playing == Some(e.app_id) {
                            ui.painter().circle_filled(rect.right_center() - vec2(8.0, 0.0), 3.5, t.in_game);
                        }
                        if let Setup::Downloading(d) = &setup {
                            let frac = d.fraction();
                            let track = Rect::from_min_max(pos2(icon.right() + 7.0, rect.bottom() - 2.5), pos2(rect.right() - 6.0, rect.bottom() - 1.0));
                            ui.painter().rect_filled(track, CornerRadius::ZERO, t.raised);
                            let fill = Rect::from_min_size(track.min, vec2(track.width() * frac, track.height()));
                            ui.painter().rect_filled(fill, CornerRadius::ZERO, if d.paused { t.text_faint } else { t.accent });
                        }
                        let id = e.app_id;
                        self.game_menu(t, ctx, &resp, id, e.installed.is_some(), ctx.state.playing == Some(id));
                        if resp.drag_started_by(egui::PointerButton::Primary) {
                            self.dragging_game = Some((id, e.name.to_owned()));
                        }
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.selected = Some(id);
                            self.custom_selected = None;
                            self.plugin_selected = None;
                            self.collections_view = None;
                        }
                    }
                });
                ui.add_space(6.0);
            }
            let non_steam_total = shortcuts.len() + plugin_shortcuts.len();
            if non_steam_total > 0 {
                let key = "sys:non_steam";
                let mut open = true;
                if group_headers {
                    open = self.is_group_open(ui, key, searching);
                    let (hrect, hresp) = ui.allocate_exact_size(vec2(ui.available_width() - 4.0, 24.0), Sense::click());
                    let hhover = ui.ctx().animate_bool_with_time(hresp.id, hresp.hovered(), 0.08);
                    let hresp = hresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    if hresp.clicked() {
                        self.toggle_group(ui, key, searching);
                        open = !open;
                    }
                    group_context_menu(&hresp, None, total_groups, &mut group_act);
                    ui.painter().rect_filled(hrect, CornerRadius::ZERO, w::mix(t.raised.gamma_multiply(0.45), t.surface_hover.gamma_multiply(0.55), hhover));
                    let mark = if open { "−" } else { "+" };
                    let suffix = if show_counts { format!(" ({})", non_steam_total) } else { String::new() };
                    let label = format!("{mark} {}{suffix}", t!("Non-Steam").to_uppercase());
                    ui.painter().text(pos2(hrect.left() + 4.0, hrect.center().y), Align2::LEFT_CENTER, label, w::font(11.5), w::mix(t.text_dim, t.text, hhover));
                }
                if open {
                    for (pkey, pname) in &plugin_shortcuts {
                        let sel = self.plugin_selected == Some(*pkey);
                        let r = ui.add(egui::Button::selectable(sel, w::text(format!("{}  {}", icons::CONTROLLER, pname), fs, t.text)).min_size(vec2(ui.available_width() - 4.0, row_h)));
                        if r.clicked() {
                            self.plugin_selected = Some(*pkey);
                            self.custom_selected = None;
                            self.selected = None;
                            self.collections_view = None;
                        }
                    }
                    for &i in &shortcuts {
                        let g = &self.custom[i];
                        let sel = self.custom_selected == Some(i);
                        let r = ui.add(egui::Button::selectable(sel, w::text(format!("{}  {}", icons::CONTROLLER, g.name), fs, t.text)).min_size(vec2(ui.available_width() - 4.0, row_h)));
                        if r.clicked() {
                            self.custom_selected = Some(i);
                            self.plugin_selected = None;
                            self.selected = None;
                            self.collections_view = None;
                        }
                    }
                    ui.add_space(6.0);
                } else {
                    ui.add_space(2.0);
                }
            }
            if !self.hidden.is_empty() {
                w::check(ui, t, &mut self.show_hidden, w::text(t!("Show hidden games"), 12.0, t.text_faint));
            }
        });
        drop(items);
        if let Some((col_idx, app_id)) = drop_add {
            self.add_game_to_collection(col_idx, app_id, ctx);
        }
        self.apply_group_menu(ui, group_act, &all_keys, searching);
    }

    fn render_whats_new(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        title: Option<&str>,
        card_width: f32,
        card_height: f32,
        card_radius: u8,
        date_above: bool,
        max_items: usize,
        gap: f32,
        _style: &themes::NodeStyle,
    ) {
        if !self.whats_new_enabled() {
            return;
        }
        let account_recent = themed_recent_games(ctx);
        let ids: Vec<AppId> = account_recent.iter().map(|(id, _, _)| *id).collect();
        let (posts, loading) = self.whats_new_posts_with_limit(&ids, 1, whats_new::DEFAULT_MAX_AGE_SECS);
        if posts.is_empty() && !loading {
            return;
        }
        let mut hide = false;
        let scroll_delta = title.map(|hdr| themed_shelf_header(ui, t, hdr, false, Some(&mut hide))).unwrap_or(0.0);
        if hide {
            self.set_whats_new_enabled(false);
            ctx.toast(t!("What's new hidden. You can turn it back on in Settings → Library."));
            ui.ctx().request_repaint();
            return;
        }
        ui.add_space(4.0);
        let radius = CornerRadius::same(card_radius);
        let top_off = if date_above { 18.0 } else { 0.0 };
        let limit = max_items.max(1);
        let actual_w = card_width.max(1.0);
        let actual_h = card_height.max(1.0);
        let card = vec2(actual_w, top_off + actual_h + 58.0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        themed_shelf_scroll(ui, "whats-new-themed", scroll_delta).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                if posts.is_empty() {
                    for _ in 0..limit.min(5) {
                        let (r, _) = ui.allocate_exact_size(card, Sense::hover());
                        w::skeleton(ui, t, r, radius);
                    }
                }
                for (id, index, e) in posts.iter().take(limit) {
                    let (r, resp) = ui.allocate_exact_size(card, Sense::click());
                    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                    if date_above {
                        let age = now.saturating_sub(e.time) / 86_400;
                        let when = match age {
                            0 => t!("Today").to_string(),
                            1 => t!("Yesterday").to_string(),
                            2..=6 => t!("This week").to_string(),
                            _ => ui::date(e.time),
                        };
                        ui.painter().text(r.left_top(), Align2::LEFT_TOP, when, w::font(11.5), t.text_faint);
                    }
                    let img = Rect::from_min_size(r.min + vec2(0.0, top_off), vec2(actual_w, actual_h));
                    match e.capsule.as_deref().or(e.header.as_deref()) {
                        Some(u) => w::image_or_title(ui, t, img, u, &e.title, radius),
                        None => w::image_or_title(ui, t, img, &art::header(*id), &e.title, radius),
                    }
                    if hover > 0.0 {
                        ui.painter().rect_stroke(img, radius, Stroke::new(1.5, t.accent.gamma_multiply(hover)), egui::StrokeKind::Inside);
                    }
                    let text_rect = Rect::from_min_max(pos2(r.left(), img.bottom() + 6.0), r.max);
                    let mut job = egui::text::LayoutJob::simple(e.title.clone(), w::font(14.0), t.text_dim, actual_w);
                    job.wrap.max_rows = 2;
                    job.wrap.overflow_character = Some('…');
                    let galley = ui.painter().layout_job(job);
                    ui.painter().galley(text_rect.min, galley, t.text_dim);
                    let game = ctx.state.app_name(*id).unwrap_or_default().to_string();
                    let game_galley = ui.painter().layout_no_wrap(game, w::font(12.0), t.text_faint);
                    let badge = Rect::from_min_size(pos2(r.left(), r.bottom() - 20.0), vec2((game_galley.size().x + 28.0).min(actual_w), 20.0));
                    ui.painter().rect_filled(badge, CornerRadius::ZERO, t.raised);
                    let icon = Rect::from_min_size(badge.min + vec2(0.0, 1.0), vec2(18.0, 18.0));
                    let icon_url = ctx.state.apps.as_ref().and_then(|a| a.get(id)).and_then(|o| o.icon.as_deref()).map(|h| art::icon(*id, h));
                    let fallback = art::header(*id);
                    let urls: Vec<_> = icon_url.as_deref().into_iter().chain([fallback.as_str()]).collect();
                    w::paint_cover_first(ui, icon, &urls, CornerRadius::ZERO);
                    ui.painter_at(badge).galley(pos2(icon.right() + 5.0, badge.center().y - game_galley.size().y * 0.5), game_galley, t.text_faint);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.reader = Some(Reader { app: *id, index: *index });
                    }
                }
            });
        });
    }

    fn render_recent_games(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        title: Option<&str>,
        featured_first: bool,
        featured_width: f32,
        capsule_width: f32,
        capsule_height: f32,
        card_radius: u8,
        gap: f32,
        _style: &themes::NodeStyle,
    ) {
        let account_recent = themed_recent_games(ctx);
        if account_recent.is_empty() {
            return;
        }
        let scroll_delta = title.map(|hdr| themed_shelf_header(ui, t, hdr, true, None)).unwrap_or(0.0);
        let played = account_recent[0].2;
        let when = match playtime_unix_now().and_then(|now| local_playtime_days_ago(played, now, local_playtime_timestamp)) {
            Some(0) => t!("Today").to_string(),
            Some(1) => t!("Yesterday").to_string(),
            Some(2..=6) => t!("This week").to_string(),
            _ => ui::date(played),
        };
        ui.label(w::text(when, 11.5, t.text_faint));
        ui.add_space(4.0);
        let avail = ui.available_width();
        let radius = CornerRadius::same(card_radius);
        let mut launch: Option<(AppId, PathBuf)> = None;
        let mut stop: Option<Command> = None;
        let mut install: Option<AppId> = None;

        themed_shelf_scroll(ui, "recent-games-themed", scroll_delta).show(ui, |ui| {
          ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            let skip = if featured_first {
                let (fid, fname, _) = &account_recent[0];
                let finstalled = ctx.local.games.iter().find(|g| g.app_id == *fid).cloned();
                let fplaying = ctx.state.playing == Some(*fid);
                let stop_offer = if fplaying { LibraryStop::offered(ctx.state, *fid) } else { None };
                let flaunching = !fplaying && ctx.state.launching == Some(*fid);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let cancel_scope = flaunching.then(|| finstalled.as_ref()
                    .and_then(|game| ctx.state.pending_launch_cancel_for_copy(game))).flatten();
                let feat_w = featured_width.min(avail).max(1.0);
                let (rect, resp) = ui.allocate_exact_size(vec2(feat_w, capsule_height), Sense::click());
                let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                let artwork = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 92.0));
                if !w::paint_cover_first(ui, artwork, &[&art::header(*fid), &art::hero(*fid)], radius) {
                    w::placeholder(ui, t, artwork, fname, radius);
                }
                if hover > 0.01 {
                    ui.painter().rect_stroke(rect, radius, Stroke::new(1.5, t.accent.gamma_multiply(hover)), egui::StrokeKind::Inside);
                }
                let bar_h = 92.0;
                let bar_rect = Rect::from_min_max(pos2(rect.left(), rect.bottom() - bar_h), rect.max);
                // Dimmed artwork beneath the cool translucent playtime pane.
                w::paint_cover_first(ui, bar_rect, &[&art::header(*fid)], radius);
                paint_featured_pane(ui, t, bar_rect, card_radius);

                let btn_size = (bar_rect.width() - 16.0).clamp(0.0, 62.0);
                let btn_rect = Rect::from_center_size(pos2(bar_rect.left() + 8.0 + btn_size * 0.5, bar_rect.center().y), vec2(btn_size, btn_size));
                let btn_id = ui.scope_id().with(("feat-play", *fid));
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let btn_id = btn_id.with((fplaying, flaunching, ctx.state.playing_revision,
                    cancel_scope.map(client::LaunchScope::turn_key)));
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let sense = if (flaunching && cancel_scope.is_none()) || (fplaying && stop_offer.is_none()) {
                    Sense::hover()
                } else {
                    Sense::click()
                };
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let sense = Sense::click();
                let btn_resp = ui.interact(btn_rect, btn_id, sense);
                let bhover = ui.ctx().animate_bool_with_time(btn_resp.id, btn_resp.hovered(), 0.08);
                let (btn_bg, btn_icon, btn_tip) = if fplaying {
                    if stop_offer.is_some() {
                        (t.danger, icons::STOP, t!("Stop"))
                    } else {
                        (t.raised, icons::STOP, LibraryStop::label(ctx.state, *fid))
                    }
                } else if flaunching {
                    (t.danger, icons::CLOCK, t!("Launching…"))
                } else if finstalled.is_some() {
                    (t.play, icons::PLAY, t!("Play"))
                } else {
                    (t.accent, icons::DOWNLOAD, t!("Install"))
                };
                ui.painter().rect_filled(btn_rect, CornerRadius::same(2), w::mix(btn_bg, Color32::WHITE, bhover * 0.14));
                if !fplaying && !flaunching && finstalled.is_some() {
                    // Crisp filled white play triangle matching Steam's Play button.
                    let c = btn_rect.center();
                    let tri = vec![
                        pos2(c.x - 7.0, c.y - 9.0),
                        pos2(c.x + 9.0, c.y),
                        pos2(c.x - 7.0, c.y + 9.0),
                    ];
                    ui.painter().add(egui::Shape::convex_polygon(tri, Color32::WHITE, Stroke::NONE));
                } else {
                    ui.painter().text(btn_rect.center(), Align2::CENTER_CENTER, btn_icon, w::font(20.0), Color32::WHITE);
                }
                let btn_resp = btn_resp.on_hover_text(btn_tip).on_hover_cursor(egui::CursorIcon::PointingHand);
                if fplaying {
                    stop = activate_library_stop(ui, &btn_resp, stop_offer, false)
                        .and_then(|original| original.command(ctx.state));
                } else if btn_resp.clicked() {
                    if flaunching {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if let (Some(original), Some(game)) = (cancel_scope, finstalled.as_ref())
                            && ctx.state.accepts_pending_launch_cancel_for_copy(&original, game)
                        {
                            stop = Some(Command::cancel_launch(original));
                        }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        {
                            stop = Some(Command::StopGame { app_id: *fid });
                        }
                    } else if let Some(g) = &finstalled {
                        launch = Some((*fid, g.install_dir.clone()));
                    } else {
                        install = Some(*fid);
                    }
                }

                let history = crate::offline_ui::play_history(ctx.state, &ctx.local.accounts, *fid, finstalled.as_ref());
                let played_str = if history.never { t!("Never").to_string() } else {
                    history.minutes.map(ui::playtime).unwrap_or_else(|| "—".into())
                };
                let recent = self.recent_playtime_label(ui.ctx(), ctx.state, *fid);
                paint_featured_playtime(ui, t, bar_rect, btn_rect, &played_str, recent.as_deref());

                self.game_menu(t, ctx, &resp, *fid, finstalled.is_some(), fplaying);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.selected = Some(*fid);
                }
                1
            } else {
                0
            };

            let fitted_size = vec2(capsule_width, capsule_height);
            for (id, name, _) in account_recent.iter().skip(skip) {
                let installed = ctx.local.games.iter().any(|g| g.app_id == *id);
                let r = themed_game_tile(ui, t, &art::capsule(*id), &art::header(*id), name, installed, fitted_size, card_radius);
                self.game_menu(t, ctx, &r, *id, installed, ctx.state.playing == Some(*id));
                if r.clicked() {
                    self.selected = Some(*id);
                }
            }
          });
        });

        if let Some((id, dir)) = launch {
            let args = self.launch_args_for(id);
            self.launch_or_notice(ctx, id, dir, args);
        } else if let Some(command) = stop {
            ctx.send(command);
        } else if let Some(id) = install {
            self.open_install_dialog(ctx, id);
        }
    }

    fn render_all_games(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        title: Option<&str>,
        show_count: bool,
        show_sort: bool,
        card_aspect: &str,
        card_width: f32,
        card_height: f32,
        card_radius: u8,
        gap: f32,
        _style: &themes::NodeStyle,
    ) {
        let items = self.filtered(ctx);
        if title.is_some() || show_sort {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                if let Some(hdr) = title {
                    let heading = if show_count {
                        format!("{} ({})", i18n::tr_dyn(hdr), items.len())
                    } else {
                        i18n::tr_dyn(hdr)
                    };
                    ui.label(w::text(heading, 16.0, t.text));
                }
                if show_sort {
                    ui.add_space(4.0);
                    ui.label(w::text(t!("SORT BY"), 11.0, t.text_faint));
                    let current_label = match self.sort {
                        Sort::Name => t!("Alphabetical"),
                        Sort::Recent => t!("Last Played"),
                        Sort::Playtime => t!("Hours Played"),
                        Sort::Size => t!("Size on Disk"),
                    };
                    let btn = ui.add(
                        egui::Button::new(w::text(format!("{current_label}  {}", icons::CARET_DOWN), 12.0, t.text))
                            .fill(t.raised)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(2))
                            .min_size(vec2(110.0, 24.0)),
                    );
                    egui::Popup::menu(&btn).show(|ui| {
                        ui.set_min_width(140.0);
                        for (s, lbl) in [
                            (Sort::Playtime, t!("Hours Played")),
                            (Sort::Recent, t!("Last Played")),
                            (Sort::Name, t!("Alphabetical")),
                            (Sort::Size, t!("Size on Disk")),
                        ] {
                            let mark = if self.sort == s { icons::CHECK } else { "" };
                            if w::menu_item(ui, t, mark, lbl).clicked() {
                                self.sort = s;
                                ui.close();
                            }
                        }
                    });
                }
            });
            ui.add_space(10.0);
        }
        if items.is_empty() {
            if ctx.state.apps.is_none() {
                w::loading(ui, t, t!("Loading your library…"));
            } else {
                w::empty(ui, t, icons::SEARCH, t!("No games match"), t!("Try a different search or filter."));
            }
            return;
        }
        let is_banner = card_aspect.eq_ignore_ascii_case("banner") || card_aspect == "16:9";
        let avail = ui.available_width();
        let cols = (((avail + gap) / (card_width + gap)).floor() as usize).max(1);
        let actual_w = card_width.min(avail).max(1.0);
        let actual_gap = if cols > 1 { ((avail - actual_w * cols as f32) / (cols - 1) as f32).max(gap) } else { gap };
        let ratio = if card_width > 0.0 { card_height / card_width } else if is_banner { 9.0 / 16.0 } else { 1.5 };
        let size = vec2(actual_w, (actual_w * ratio).round());
        for row in items.chunks(cols) {
            if w::skip_offscreen_row(ui, size.y) {
                ui.add_space(gap);
                continue;
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = actual_gap;
                for e in row {
                    let (primary, fallback) = if is_banner {
                        (art::header(e.app_id), art::capsule(e.app_id))
                    } else {
                        (art::capsule(e.app_id), art::header(e.app_id))
                    };
                    let r = themed_game_tile(ui, t, &primary, &fallback, e.name, e.installed.is_some(), size, card_radius);
                    self.game_menu(t, ctx, &r, e.app_id, e.installed.is_some(), ctx.state.playing == Some(e.app_id));
                    if r.clicked() {
                        self.selected = Some(e.app_id);
                    }
                }
            });
            ui.add_space(gap);
        }
    }
}

#[cfg(test)]
mod themed_library_tests {
    use super::*;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn advisory_release_requires_one_publicly_visible_build() {
        let mut b = model::Branch { name: "beta".into(), build_id: 17, ..Default::default() };
        assert_eq!(display_branch("", "beta"), "beta");
        assert_eq!(display_branch("public", "beta"), "public");
        assert_eq!(display_branch("", ""), "public");
        assert!(visible_release(&[b.clone()], "beta").is_some());
        assert!(visible_release(&[b.clone()], "public").is_none());
        assert!(visible_release(&[b.clone(), b.clone()], "beta").is_none());
        b.password = true;
        assert!(visible_release(&[b.clone()], "beta").is_none());
        b.password = false;
        b.build_id = 0;
        assert!(visible_release(&[b.clone()], "beta").is_none());
        b.build_id = 17;
        b.name = " beta".into();
        assert!(visible_release(&[b], " beta").is_none());
    }

    #[test]
    fn library_sorts_uninstalled_account_history_and_isolates_other_accounts() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 10;
        state.apps = Some([(2, model::OwnedApp {
            app_id: 2, name: "Zulu".into(), kind: "game".into(), ..Default::default()
        })].into_iter().collect());
        let row = |app_id, minutes, last| model::PlayerGame {
            app_id, playtime_minutes: minutes, last_played: Some(last), ..Default::default()
        };
        state.player_games.insert(10, Ok(vec![row(2, 40, 50)]));
        state.player_games.insert(20, Ok(vec![row(1, 900, 900)]));
        let local = local::LocalState {
            accounts: vec![model::LocalAccount {
                steam_id: 20, account_name: "fixture".into(), persona_name: "fixture".into(),
                most_recent: true, last_login: None,
            }],
            games: vec![InstalledGame {
                app_id: 1, name: "Alpha".into(), install_dir: "/fixture/Alpha".into(), library: "/fixture".into(),
                size_on_disk: 12, last_updated: None, last_update_bytes: None, last_played: Some(999),
                playtime_minutes: Some(999), state: model::InstallState::Installed,
            }],
            ..Default::default()
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        let mut library = Library::default();
        let ids = |items: Vec<Entry<'_>>| items.into_iter().map(|e| e.app_id).collect::<Vec<_>>();
        for (mode, expected) in [(Sort::Recent, [2, 1]), (Sort::Playtime, [2, 1]), (Sort::Size, [1, 2])] {
            library.sort = mode;
            assert_eq!(ids(library.filtered(&ctx)), expected);
            let mut collection = entries(&state, &local);
            ListHistory::new(&state, &local.accounts, true).sort(&mut collection, mode);
            assert_eq!(ids(collection), expected);
        }
        library.filter = Filter::Playing;
        assert_eq!(ids(library.filtered(&ctx)), [2]);
        library.filter = Filter::All;
        library.adv.play.insert(2);
        assert_eq!(ids(library.filtered(&ctx)), [2]);
    }

    #[test]
    fn default_library_counts_games_but_not_soundtracks() {
        let library = Library::default();
        let game = InstalledGame {
            app_id: 1000, name: "Game".into(),
            install_dir: "/fixture/steamapps/common/Game".into(), library: "/fixture".into(),
            size_on_disk: 4096, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        let game_entry = Entry { app_id: 1000, name: "Game", installed: Some(&game), owned: None };
        assert!(library.adv_match(&game_entry, 0));

        let music = InstalledGame {
            app_id: 2000, name: "Soundtrack".into(),
            install_dir: "/fixture/steamapps/music/Soundtrack".into(), library: "/fixture".into(),
            size_on_disk: 1024, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        let music_entry = Entry { app_id: 2000, name: "Soundtrack", installed: Some(&music), owned: None };
        // Local-only audio is still a soundtrack, not a game, even without PICS metadata.
        assert!(!library.adv_match(&music_entry, 0));
        let mut soundtracks = Library::default();
        soundtracks.soundtracks_only = true;
        assert!(soundtracks.adv_match(&music_entry, 0));
        let mut type_music = Library::default();
        type_music.adv.kinds.insert("music".into());
        assert!(type_music.adv_match(&music_entry, 0));
        let mut type_game = Library::default();
        type_game.adv.kinds.insert("game".into());
        assert!(!type_game.adv_match(&music_entry, 0));

        // Owned metadata (offline or online) keeps the same classification.
        let owned = model::OwnedApp { app_id: 2000, name: "Soundtrack".into(), kind: "music".into(), ..Default::default() };
        let owned_entry = Entry { app_id: 2000, name: "Soundtrack", installed: None, owned: Some(&owned) };
        assert!(!library.adv_match(&owned_entry, 0));
        assert!(soundtracks.adv_match(&owned_entry, 0));
    }

    #[test]
    fn common_path_row_uses_the_unified_app_kind() {
        let library = Library::default();
        // Same-named common directory; the app is PICS music, so the unified
        // app-level flag (not the fallback path) must exclude it from games.
        let common_music = InstalledGame {
            app_id: 2000, name: "Soundtrack".into(),
            install_dir: "/fixture/steamapps/common/Same".into(), library: "/fixture".into(),
            size_on_disk: 1024, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        let entry = Entry { app_id: 2000, name: "Soundtrack", installed: Some(&common_music), owned: None };
        assert!(library.adv_match_kind(&entry, 0, false));
        assert!(!library.adv_match_kind(&entry, 0, true));
        let mut type_music = Library::default();
        type_music.adv.kinds.insert("music".into());
        assert!(type_music.adv_match_kind(&entry, 0, true));
    }

    #[test]
    fn w38_detail_actions_use_the_selected_installation_not_just_the_app() {
        let id = 426;
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let fixture = |library: &str| InstalledGame {
            app_id: id,
            name: "Fixture".into(),
            install_dir: std::path::Path::new(library).join("steamapps/common/Fixture"),
            library: library.into(),
            size_on_disk: 1024,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let a = fixture("/fixture/library-a");
        let b = fixture("/fixture/library-b");
        let local = local::LocalState { games: vec![a.clone(), b.clone()], ..Default::default() };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut library = Library::default();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 13;
        for (phase, paused) in [
            (model::DownloadPhase::Downloading, true),
            (model::DownloadPhase::Verifying, false),
            (model::DownloadPhase::Finishing, false),
            (model::DownloadPhase::Failed, true),
        ] {
            state.downloads.insert(id, model::DownloadStatus {
                app_id: id,
                phase,
                paused,
                install_dir: Some(a.install_dir.clone()),
                ..Default::default()
            });
            let ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let current = library.action_for_copy(&ctx, id, Some(&a));
            let other = library.action_for_copy(&ctx, id, Some(&b));
            assert!(match current {
                MainAction::Busy { paused: p, verifying, .. } => {
                    p == paused && verifying == (phase == model::DownloadPhase::Verifying)
                        && phase != model::DownloadPhase::Failed
                }
                MainAction::DownloadIssue { paused: true, failed: true } =>
                    phase == model::DownloadPhase::Failed,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                MainAction::Finishing => phase == model::DownloadPhase::Finishing,
                _ => false,
            });
            assert!(matches!(other, MainAction::Play | MainAction::Update));
        }

        // Unknown path and an AppID-only pending row cannot replace either copy's action.
        state.downloads.get_mut(&id).unwrap().install_dir = None;
        state.download_queue.push(id);
        assert!(download_action_for_copy(&state, id, Some(&a)).is_none());
        assert!(download_action_for_copy(&state, id, Some(&b)).is_none());
        assert_eq!(download_action_for_copy(&state, id, None), Some(MainAction::Queued));

        let row = state.downloads.get_mut(&id).unwrap();
        row.install_dir = Some(a.install_dir.clone());
        row.app_id = id + 1;
        assert!(download_status_for_copy(&state, id, Some(&a)).is_none());
        state.downloads.get_mut(&id).unwrap().app_id = id;
        state.steam_id = 0;
        assert!(download_status_for_copy(&state, id, Some(&a)).is_none());
        assert!(commands.try_recv().is_err(), "presentation must not send commands");
    }

    #[test]
    fn w52_detail_pending_update_remains_unattributed_until_current_copy_tick() {
        let id = 420;
        let fixture = |root: &str| InstalledGame {
            app_id: id, name: "Fixture".into(), library: root.into(),
            install_dir: std::path::Path::new(root).join("steamapps/common/Fixture"),
            size_on_disk: 100, last_updated: None, last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::UpdateRequired,
        };
        let a = fixture("/fixture/a");
        let b = fixture("/fixture/b");
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7; state.launch_epoch = 13;
        state.account = "fixture".into();
        let idle = MainAction::Update;
        let neutral = MainAction::ViewPendingDownloads;
        assert_eq!(detail_pending_update(&state,id,Some(&a),idle), idle);
        state.download_queue.push(id);
        for copy in [&a,&b] {
            assert_eq!(download_action_for_copy(&state,id,Some(copy)), None);
            assert_eq!(detail_pending_update(&state,id,Some(copy),idle), neutral);
        }
        assert_eq!(detail_pending_update(&state,id+1,Some(&a),idle), idle);
        assert_eq!(detail_pending_update(&state,id,None,idle), idle);
        state.downloads.insert(id, model::DownloadStatus {
            app_id:id, phase:model::DownloadPhase::Verifying,
            install_dir:Some(a.install_dir.clone()), ..Default::default()
        });
        assert!(matches!(download_action_for_copy(&state,id,Some(&a)),Some(MainAction::Busy { verifying:true,.. })));
        assert_eq!(detail_pending_update(&state,id,Some(&a),idle),idle);
        assert_eq!(detail_pending_update(&state,id,Some(&b),idle),neutral);
        state.download_queue.clear();
        state.downloads.get_mut(&id).unwrap().phase=model::DownloadPhase::Done;
        assert_eq!(detail_pending_update(&state,id,Some(&b),idle),idle);
        // Dequeue before first real tick, including a retained terminal tick.
        assert!(pending_change_facts(id,false,false,None,Some((id,11))));
        assert!(pending_change_facts(id,false,false,state.downloads.get(&id),Some((id,11))));
        assert!(!pending_change_facts(id,false,false,None,Some((id+1,11))));
        assert!(!pending_change_facts(id,false,false,None,None));
        assert!(!pending_change_facts(id,false,false,state.downloads.get(&id),None));
        state.download_queue.push(id);
        state.steam_id=0;
        assert_eq!(detail_pending_update(&state,id,Some(&b),idle),idle);
    }

    #[test]
    fn w52_detail_integrity_is_independent_read_only_and_running_has_priority() {
        use MainAction::*;
        for action in [Play, Update, ViewPendingDownloads] {
            assert_eq!(project_detail_integrity_action(action,true,true), IntegrityVerification);
            assert_eq!(project_detail_integrity_action(action,true,false), action);
            assert_eq!(project_detail_integrity_action(action,false,true), action);
        }
        let progress = Busy { fraction:0.5, verifying:true, paused:false };
        for action in [Running, Preparing, progress, Queued, DownloadIssue {paused:true,failed:true}, Install, StorePage] {
            assert_eq!(project_detail_integrity_action(action,true,true),action);
        }
        use client::{IntegrityVerifyPhase as Phase, IntegrityVerifyOutcome as Outcome};
        for (phase, expected) in [(Phase::Running, IntegrityVerification),
            (Phase::CancelRequested, IntegrityVerification), (Phase::Terminal(Outcome::Cancelled), Play)]
        {
            assert_eq!(project_detail_integrity_action(Play,true,phase.active()),expected);
        }
        assert_eq!(detail_integrity_stamp(&client::State::default(),42),None);
    }

    #[test]
    fn soundtrack_actions_never_enter_install_or_uri_mutations() {
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut state = client::State::default();
        state.apps = Some([
            (9000, model::OwnedApp { app_id: 9000, kind: "music".into(), ..Default::default() }),
            (9001, model::OwnedApp { app_id: 9001, kind: "game".into(), ..Default::default() }),
        ].into_iter().collect());
        let music = InstalledGame {
            app_id: 9000, name: "Track".into(),
            install_dir: "/fixture/steamapps/music/Track".into(), library: "/fixture".into(),
            size_on_disk: 1024, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        let local = local::LocalState { games: vec![music], ..Default::default() };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut library = Library::default();
        {
            let ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            // Not-downloaded audio is a store page, never the game installer.
            assert_eq!(library.action_for_copy(&ctx, 9000, None), MainAction::StorePage);
            // Ordinary game behavior is unchanged.
            assert_eq!(library.action_for_copy(&ctx, 9001, None), MainAction::Install);
        }

        // L08.06: failed and paused-failed downloads must not revert to Install.
        {
            let mut failed_state = state.clone();
            failed_state.downloads.insert(
                9001,
                model::DownloadStatus {
                    app_id: 9001,
                    phase: model::DownloadPhase::Failed,
                    paused: true,
                    error: Some("HTTP 403".into()),
                    ..Default::default()
                },
            );
            let ctx = Ctx::new(&failed_state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert_eq!(
                library.action_for_copy(&ctx, 9001, None),
                MainAction::DownloadIssue { paused: true, failed: true }
            );

            failed_state.downloads.get_mut(&9001).unwrap().paused = false;
            let ctx = Ctx::new(&failed_state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert_eq!(
                library.action_for_copy(&ctx, 9001, None),
                MainAction::DownloadIssue { paused: false, failed: true }
            );

            // Explicit user cancellation returns to Install.
            failed_state.downloads.get_mut(&9001).unwrap().error = Some("Download canceled.".into());
            let ctx = Ctx::new(&failed_state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert_eq!(library.action_for_copy(&ctx, 9001, None), MainAction::Install);
        }

        // C05.05: shortcut errors map raw English engine strings without leaking paths.
        {
            let prog = format_shortcut_error("program file unavailable: /secret/dir/app");
            assert!(!prog.contains("program file unavailable") && !prog.contains("/secret/dir"), "{prog}");
            let cwd = format_shortcut_error("working directory not found: /secret/cwd");
            assert!(!cwd.contains("working directory not found") && !cwd.contains("/secret/cwd"), "{cwd}");
        }

        for action in ["install", "uninstall", "verify", "update"] {
            library.selected = Some(9000);
            library.pending = Some(action.into());
            library.dialog = None;
            library.install_dialog = None;
            let mut registry = extensions::Registry::default();
            let mut actions = Vec::new();
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.run_pending(&mut ctx);
            assert!(library.pending.is_none(), "{action}: pending must be consumed");
            assert!(library.dialog.is_none(), "{action}: must not open Uninstall");
            assert!(library.install_dialog.is_none(), "{action}: must not open Install");
            assert!(commands.try_recv().is_err(), "{action}: must not send a mutation command");
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn offline_saved_library_play_return_and_reconnect() {
        use client::{Event, Link, State};
        let mut state = State::default();
        let login = || Event::LoggedIn { steam_id: 17, account: "fixture".into() };
        let game = InstalledGame {
            app_id: 42, name: "离线".into(), install_dir: "/fixture/game".into(), library: "/fixture".into(),
            size_on_disk: 0, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        let required = InstalledGame { state: model::InstallState::UpdateRequired, install_dir: "/fixture/card".into(), ..game.clone() };
        let local = local::LocalState { installations: vec![required.clone()], games: vec![game.clone()], ..Default::default() };
        assert!(offline_update_required(false, &local, 42, &required.install_dir));
        assert!(!offline_update_required(true, &local, 42, &required.install_dir));
        assert!(!offline_update_required(false, &local, 42, &game.install_dir));
        assert!(!offline_update_required(false, &local, 43, &required.install_dir));
        let action = |state: &State, g: &InstalledGame| installed_action(state, g, || true);
        state.apply(&Event::Connecting);
        state.apply(&Event::ConnectionError { account: "fixture".into(), message: "offline".into(), offline_ready: true });
        state.apply(&Event::Connecting);
        state.apply(&Event::Link(Link::Offline));
        state.apply(&login());
        assert_eq!(action(&state, &game), MainAction::Update);
        state.apply(&Event::Apps(vec![model::OwnedApp {
            app_id: 42, name: game.name.clone(), kind: "game".into(),
            branches: vec![model::Branch { name: "public".into(), build_id: 2, ..Default::default() }],
            ..Default::default()
        }]));
        assert_eq!(action(&state, &game), MainAction::Play);
        for status in [model::InstallState::UpdateRequired, model::InstallState::Downloading, model::InstallState::Unknown] {
            let other = InstalledGame { state: status, ..game.clone() };
            assert_eq!(action(&state, &other), MainAction::Update);
        }
        state.apply(&Event::GameLaunching { app_id: 42 });
        assert_eq!(action(&state, &game), MainAction::Preparing);
        state.apply(&Event::GameStarted { app_id: 42 });
        assert_eq!(action(&state, &game), MainAction::Running);
        state.apply(&Event::GameStopped { app_id: 42 });
        state.apply(&Event::OfflinePlaytime(vec![(42, 120, 120)]));
        assert_eq!(action(&state, &game), MainAction::Play);
        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
        assert_eq!(action(&state, &game), MainAction::Play);
        state.apply(&Event::GameStarted { app_id: 42 });
        state.apply(&Event::Link(Link::Online));
        state.apply(&login());
        assert_eq!(state.offline_playtime[&42], (120, 120));
        assert_eq!(action(&state, &game), MainAction::Running);
        state.apply(&Event::GameStopped { app_id: 42 });
        assert_eq!(action(&state, &game), MainAction::Update);
        assert_eq!(installed_action(&state, &game, || false), MainAction::Play);
    }

    fn cloud_stage_fixture(app_id: AppId) -> InstalledGame {
        InstalledGame {
            app_id,
            name: "Fixture".into(),
            install_dir: "/fixture/game".into(),
            library: "/fixture".into(),
            size_on_disk: 0,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        }
    }

    #[test]
    fn w52_cloud_cta_requires_the_current_authenticated_begin() {
        use client::{Event, Link, State};

        let mut state = State::default();
        let game = cloud_stage_fixture(42);
        let app_id = game.app_id;
        let login = || Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        state.apply(&login());
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::CloudSyncing { app_id });
        // Reproduce the real pre-epoch latch rather than merely an empty state.
        assert!(state.cloud_syncing.contains(&app_id));
        assert!(!shows_current_cloud_sync(&state, app_id));
        assert_eq!(installed_action(&state, &game, || false), MainAction::Play);
        state.launching = Some(app_id);
        assert_eq!(installed_action(&state, &game, || false), MainAction::Preparing);
        state.launching = None;

        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.cloud_syncing.insert(app_id); // current login, no matching begin
        assert!(!shows_current_cloud_sync(&state, app_id));
        assert_eq!(installed_action(&state, &game, || false), MainAction::Play);
        state.apply(&Event::CloudSyncing { app_id });
        assert!(shows_current_cloud_sync(&state, app_id));
        assert_eq!(installed_action(&state, &game, || false), MainAction::Syncing);
        assert_eq!(installed_action(&state, &game, || true), MainAction::Update);
        state.playing = Some(app_id);
        assert_eq!(installed_action(&state, &game, || false), MainAction::Running);
        state.playing = None;

        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
        assert!(!shows_current_cloud_sync(&state, app_id));
        assert_eq!(installed_action(&state, &game, || false), MainAction::Play);
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::CloudSyncing { app_id });
        assert!(state.cloud_syncing.contains(&app_id));
        assert!(!shows_current_cloud_sync(&state, app_id)); // transport alone does not re-arm
        state.apply(&login());
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        assert!(!shows_current_cloud_sync(&state, app_id));
        state.apply(&Event::CloudSyncing { app_id });
        assert!(shows_current_cloud_sync(&state, app_id));
    }

    #[test]
    fn w52_cloud_cta_rejects_prior_epoch_held_result_during_fresh_sync() {
        use client::state::CurrentCloudPresentation::{Failed, Syncing, Synchronized};
        use client::{Event, LaunchArgs, LaunchOutcome, LaunchPhase, LaunchScope, Link, State};

        let mut state = State::default();
        let game = cloud_stage_fixture(42);
        let app_id = game.app_id;
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id, turn: 1, phase: LaunchPhase::Cloud };
        let login = || Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        let epoch = |epoch| Event::LaunchEpoch { owner: 7, epoch };
        let begin = Event::CloudSyncing { app_id };
        let token = std::sync::Arc::new(());
        let old_origin = Event::CloudReviewOrigin {
            owner: 7, epoch: 9, app_id, report: token.clone(), origin: Some(scope),
        };
        let old = Event::CloudReport {
            report: model::CloudReport { app_id, review: Some(token), finished: 10,
                conflicts: vec![model::CloudConflict { name: "fixture".into(),
                    local_size: 4, local_time: 1, cloud_time: 2, cloud_size: 8 }], ..Default::default() },
            held_launch: Some(LaunchArgs::user(String::new())),
        };

        state.apply(&login());
        state.apply(&epoch(9));
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
        state.apply(&begin);
        state.apply(&old_origin);
        state.apply(&old);
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::HeldCloudReview });

        state.apply(&Event::Link(Link::Offline));
        state.apply(&login());
        state.apply(&epoch(10));
        state.apply(&Event::Link(Link::Online));
        state.apply(&begin);
        state.apply(&old_origin);
        state.apply(&old);
        assert_eq!(state.current_cloud_presentation(app_id), Some(Syncing));
        assert_eq!(installed_action(&state, &game, || false), MainAction::Syncing);
        assert_eq!(installed_action(&state, &cloud_stage_fixture(43), || false), MainAction::Play);

        state.apply(&Event::CloudReport { report: model::CloudReport {
            app_id, finished: 11, errors: vec![(String::new(), "Cloud read failed.".into())],
            ..Default::default()
        }, held_launch: None });
        assert_eq!(state.current_cloud_presentation(app_id), Some(Failed));
        assert_eq!(installed_action(&state, &game, || false), MainAction::Play);
        state.apply(&begin);
        assert_eq!(installed_action(&state, &game, || false), MainAction::Syncing);
        state.apply(&Event::CloudReport { report: model::CloudReport {
            app_id, finished: 12, up_to_date: 1, ..Default::default()
        }, held_launch: None });
        assert_eq!(state.current_cloud_presentation(app_id), Some(Synchronized));
        assert_eq!(installed_action(&state, &game, || false), MainAction::Play);
    }

    #[test]
    fn w52_cloud_cta_switches_apps_and_recovers_from_a_paired_failure() {
        use client::{Event, Link, State};
        use client::state::CurrentCloudPresentation::{Failed, Synchronized};

        let mut state = State::default();
        let a = cloud_stage_fixture(42);
        let b = cloud_stage_fixture(43);
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Link(Link::Online));

        state.apply(&Event::CloudSyncing { app_id: a.app_id });
        assert!(shows_current_cloud_sync(&state, a.app_id));
        assert_eq!(installed_action(&state, &a, || false), MainAction::Syncing);
        assert!(!shows_current_cloud_sync(&state, b.app_id));
        assert_eq!(installed_action(&state, &b, || false), MainAction::Play);
        assert_eq!(installed_action(&state, &a, || false), MainAction::Syncing);
        state.apply(&Event::CloudSyncing { app_id: b.app_id });

        state.apply(&Event::CloudReport {
            report: model::CloudReport {
                app_id: a.app_id,
                finished: 10,
                errors: vec![(String::new(), "Cloud read failed.".into())],
                ..Default::default()
            },
            held_launch: None,
        });
        assert_eq!(state.current_cloud_presentation(a.app_id), Some(Failed));
        assert!(!shows_current_cloud_sync(&state, a.app_id));
        assert_eq!(installed_action(&state, &a, || false), MainAction::Play);
        assert_eq!(installed_action(&state, &b, || false), MainAction::Syncing);

        state.apply(&Event::CloudSyncing { app_id: a.app_id });
        assert_eq!(installed_action(&state, &a, || false), MainAction::Syncing);
        state.apply(&Event::CloudReport {
            report: model::CloudReport {
                app_id: a.app_id,
                finished: 11,
                up_to_date: 1,
                ..Default::default()
            },
            held_launch: None,
        });
        assert_eq!(state.current_cloud_presentation(a.app_id), Some(Synchronized));
        assert!(!shows_current_cloud_sync(&state, a.app_id));
        assert_eq!(installed_action(&state, &a, || false), MainAction::Play);
        assert_eq!(installed_action(&state, &b, || false), MainAction::Syncing);
    }

    #[test]
    fn game_language_saved_preference_only_applies_to_the_selected_title() {
        let mut library = Library::default();
        library.set_game_language(42, "schinese");
        let saved: Saved = serde_json::from_str(&library.save().unwrap()).unwrap();
        assert_eq!(saved.games[&42].language, "schinese");
        assert!(!saved.games.contains_key(&43));
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("steamapps/common/game");
        std::fs::create_dir_all(&dir).unwrap();
        let file = tmp.path().join("steamapps/appmanifest_42.acf");
        let text = r#""AppState" { "UserConfig" { "language" "japanese" "BetaKey" "preview" } }"#;
        std::fs::write(&file, text).unwrap();
        let game = InstalledGame {
            app_id: 42, name: "Game".into(), install_dir: dir, library: tmp.path().into(), size_on_disk: 1024,
            last_updated: None, last_update_bytes: None, last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
        };
        let prefs = |lang: &str, version: &str| game_download_preferences(lang, version, Some(&game), None);
        assert_eq!(prefs("", ""), ("japanese".into(), "preview".into()));
        assert_eq!(prefs(&saved.games[&42].language, ""), ("schinese".into(), "preview".into()));
        assert_eq!(prefs("", "public"), ("japanese".into(), "public".into()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }

    #[test]
    fn plugin_metadata_excludes_private_games_and_only_shares_explicit_visible_imports_with_the_owner() {
        let mut library = Library { account: Some(42), ..Default::default() };
        library.games.insert(12, GameSettings { private: true, ..Default::default() });
        library.hidden.insert(13);
        assert!(library.visible_to_plugins(11));
        for id in [0, 12, 13] {
            assert!(!library.visible_to_plugins(id));
        }

        let selected = |id: u32, name: &str, hidden: bool| local::shortcuts::Shortcut {
            name: name.into(), app_id: id, exe: format!("/private/bin/{id}"), hidden, ..Default::default()
        };
        let legacy: CustomGame = serde_json::from_str(r#"{"name":"Old","steam_app_id":80}"#).unwrap();
        assert!(serde_json::to_value(&legacy).unwrap().get("visible_import_owner").is_none());
        library.custom.push(legacy);
        let auto = CustomGame { steam_app_id: Some(81), name: "Other".into(), exe: "/private/bin/81".into(), ..Default::default() };
        assert_eq!(auto.steam_app_id, Some(81));
        library.custom.push(auto);
        library.import_shortcuts(vec![
            selected(100, "Selected", false), selected(101, "Hidden in Steam", true),
            selected(102, "", false), selected(12, "Private in Aurora", false), selected(13, "Hidden in Aurora", false),
        ]);
        assert_eq!(library.imported_shortcut_names(42).collect::<Vec<_>>(), [(100, "Selected")]);
        assert_eq!(library.imported_shortcut_names(7).count(), 0);
        library.account = Some(7);
        assert_eq!(library.imported_shortcut_names(7).count(), 0);
        assert_eq!(library.imported_shortcut_names(42).count(), 0);
    }

    #[test]
    fn w30_legacy_verify_admission_rejects_first_row_guess_and_stale_copy() {
        let root = PathBuf::from("fixture/library");
        let game = InstalledGame { app_id: 42, name: "Game".into(),
            install_dir: root.join("steamapps/common/game"), library: root.clone(),
            size_on_disk: 100, last_updated: Some(1), last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed };
        assert!(exact_legacy_verify_copy(&[game.clone()], &[root.clone()], &game));
        assert!(!exact_legacy_verify_copy(&[game.clone()], &[], &game));
        assert!(!exact_legacy_verify_copy(&[game.clone(), game.clone()], &[root.clone()], &game));
        let other_root = PathBuf::from("fixture/removable");
        let other = InstalledGame { library: other_root.clone(), install_dir: other_root.join("steamapps/common/game"), ..game.clone() };
        assert!(!exact_legacy_verify_copy(&[game.clone(), other], &[root.clone(), other_root], &game));
        let changed = InstalledGame { last_updated: Some(2), ..game.clone() };
        assert!(!exact_legacy_verify_copy(&[changed], &[root.clone()], &game));
        let alias = InstalledGame { app_id: 43, ..game.clone() };
        assert!(!exact_legacy_verify_copy(&[game.clone(), alias], &[root], &game));
    }

    #[test]
    fn w30_native_launch_options_owner_restart_and_aba_compare() {
        let app = 42;
        let user_a = 1001;
        let user_b = 1002;
        // Generic saved settings can contain an obsolete unowned value;
        // the private file never reads or adopts it.
        let old: Saved = serde_json::from_str(r#"{"games":{"42":{"args":"legacy"}}}"#).unwrap();
        let empty = LaunchOptionsBook::default();
        let a0 = empty.snapshot(user_a, app);
        assert_eq!(old.games[&app].args, "legacy");
        assert_eq!(a0.text, "");
        let a1 = empty.compared(user_a, app, &a0, "first").unwrap();
        let b0 = a1.snapshot(user_b, app);
        assert_eq!(b0.text, "");
        assert!(a1.compared(user_b, app, &a0, "wrong owner").is_none());
        assert!(a1.compared(user_b, app + 1, &b0, "wrong app").is_none());
        let b1 = a1.compared(user_b, app, &b0, "second").unwrap();
        let restarted: LaunchOptionsBook = serde_json::from_slice(&serde_json::to_vec(&b1).unwrap()).unwrap();
        assert!(restarted.valid());
        assert_eq!(restarted.text(user_a, app), "first");
        assert_eq!(restarted.text(user_b, app), "second");
        let a_saved = restarted.snapshot(user_a, app);
        let replaced = restarted.compared(user_a, app, &a_saved, "new").unwrap();
        let restored = replaced.compared(user_a, app, &replaced.snapshot(user_a, app), "first").unwrap();
        assert!(restored.compared(user_a, app, &a_saved, "late old draft").is_none());
        assert_eq!(restored.text(user_b, app), "second");
        assert_eq!(restored.snapshot(user_a, app).revision, 3);
        // A staged in-memory candidate is not an acknowledged save.
        let earlier = restored.snapshot(user_a, app);
        let candidate = restored.compared(user_a, app, &earlier, "failed store").unwrap();
        assert_eq!(restored.snapshot(user_a, app).text, "first");
        assert_eq!(candidate.snapshot(user_a, app).text, "failed store");
        assert!(restored.compared(user_a, app, &earlier, &"x".repeat(65537)).is_none());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w30_native_launch_options_real_private_file_rejects_stale_lock_and_untrusted_store() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let before = LaunchOptionsBook::read(dir.path()).unwrap();
        let expected = before.snapshot(17, 42);
        let saved = LaunchOptionsBook::store_compared(dir.path(), 17, 42, &expected, "alpha").unwrap();
        assert_eq!(LaunchOptionsBook::read(dir.path()).unwrap().text(17, 42), "alpha");
        assert!(LaunchOptionsBook::store_compared(dir.path(), 17, 42, &expected, "stale").is_err());
        let expected = saved.snapshot(17, 42);
        let lock = LaunchOptionsBook::locked_dir(dir.path()).unwrap();
        assert!(LaunchOptionsBook::store_compared(dir.path(), 17, 42, &expected, "busy").is_err());
        drop(lock);
        assert_eq!(LaunchOptionsBook::read(dir.path()).unwrap().text(17, 42), "alpha");
        let path = dir.path().join(LaunchOptionsBook::FILE);
        std::fs::write(&path, b"invalid").unwrap();
        assert!(LaunchOptionsBook::store_compared(dir.path(), 17, 42, &expected, "recovery").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"invalid");
    }

    #[test]
    fn plugin_metadata_empty_options_match_aurora_without_reading_steam_config() {
        let mut library = Library::default();
        assert!(library.empty_user_launch_options(42));
        for args in ["", " ", "--credential=private", "MANGOHUD=1 %command%"] {
            library.games.insert(42, GameSettings { args: args.into(), ..Default::default() });
            assert_eq!(library.empty_user_launch_options(42), args.is_empty());
        }
        library.hidden.insert(43);
        assert!(!library.empty_user_launch_options(43));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn shortcut_prefix_choice_explicit_picks_keep_metadata_private() {
        let mut lib = Library::default();
        lib.account = Some(42);
        let pick = |id, hidden| local::shortcuts::Shortcut {
            name: "Shared".into(), exe: "/games/shared.exe".into(), app_id: id, hidden,
            ..Default::default()
        };
        assert_eq!(lib.import_shortcuts(vec![]), 0);
        assert_eq!(lib.import_shortcuts(vec![pick(21, false), pick(22, true)]), 2);
        assert_eq!(lib.custom[1].visible_import_owner, None);
        assert_eq!(lib.prefix_entry(lib.custom[1].key(), 42).unwrap().1, 22);
        lib.account = Some(7);
        assert_eq!(lib.import_shortcuts(vec![pick(22, false)]), 1);
        assert!(lib.prefix_entry(lib.custom[1].key(), 7).is_none());
        assert_eq!(lib.custom[1].owner_account_id, Some(42));
        assert_eq!(lib.custom[2].owner_account_id, Some(7));
    }

    #[test]
    fn shortcut_prefix_choice_is_bound_to_the_selected_entry_and_session() {
        let mut lib = Library::default();
        lib.account = Some(42);
        lib.custom.push(CustomGame { exe: "/games/a.exe".into(), steam_app_id: Some(100), ..Default::default() });
        let key = lib.custom[0].key();
        assert!(lib.prefix_entry(key, 42).is_none());
        lib.custom[0].visible_import_owner = Some(42);
        assert_eq!(lib.prefix_entry(key, 42), Some(("/games/a.exe", 100)));
        lib.prefix_choice = Some(ShortcutPrefixChoice { owner: 42, epoch: 9, key, history: None });
        assert!(lib.launch_dialog_pending());
        assert_eq!(lib.take_prefix_choice(42,9,false).map(|c| c.key), None);
        assert!(!lib.launch_dialog_pending());
        lib.prefix_choice = Some(ShortcutPrefixChoice { owner: 42, epoch: 9, key, history: None });
        assert_eq!(lib.take_prefix_choice(7,9,true).map(|c| c.key), None);
        lib.prefix_choice = Some(ShortcutPrefixChoice { owner: 42, epoch: 9, key, history: None });
        lib.cancel_shortcut_dialogs();
        assert_eq!(lib.take_prefix_choice(42,9,true).map(|c| c.key), None);
        lib.custom[0].visible_import_owner = None;
        lib.custom[0].prefix_owner = Some(42);
        lib.prefix_choice = Some(ShortcutPrefixChoice { owner: 42, epoch: 9, key, history: None });
        assert_eq!(lib.take_prefix_choice(42,9,true).map(|c| c.key), Some(key));
        assert_eq!(lib.take_prefix_choice(42,9,true).map(|c| c.key), None);
        lib.prefix_choice = Some(ShortcutPrefixChoice { owner: 42, epoch: 9, key, history: None });
        lib.custom[0].args = "--changed".into();
        assert_eq!(lib.take_prefix_choice(42,9,true).map(|c| c.key), None);
    }

    #[test]
    fn w35_delayed_prefix_history_consumes_exact_review_and_rejects_replacement() {
        let mut lib = Library { account: Some(42), ..Default::default() };
        let pick = local::shortcuts::Shortcut {
            name: "Fixture".into(),
            exe: "/synthetic/test.exe".into(),
            app_id: 101,
            ..Default::default()
        };
        assert_eq!(lib.import_shortcuts(vec![pick]), 1);
        let key = lib.custom[0].key();
        let choice = |lib: &Library| ShortcutPrefixChoice {
            owner: 42, epoch: 9, key,
            history: shortcut_launch_history::Target::capture(lib, 42, key),
        };
        let current = shortcut_launch_history::Target::capture(&lib, 42, key).unwrap();
        let pending = choice(&lib);
        assert!(current.matches_review(Some(&pending), 42, 9, key));
        assert!(!current.matches_review(Some(&pending), 42, 10, key));
        assert!(!current.matches_review(Some(&pending), 7, 9, key));
        let unproven = ShortcutPrefixChoice { history: None, ..choice(&lib) };
        assert!(!current.matches_review(Some(&unproven), 42, 9, key));
        lib.prefix_choice = Some(pending);
        assert!(lib.take_prefix_choice(42, 9, false).is_none());
        assert!(lib.take_prefix_choice(42, 9, true).is_none());
        lib.prefix_choice = Some(choice(&lib));
        assert!(lib.take_prefix_choice(42, 10, true).is_none());
        lib.prefix_choice = Some(choice(&lib));
        assert!(lib.take_prefix_choice(42, 9, true).is_some());
        assert!(lib.take_prefix_choice(42, 9, true).is_none());
        lib.prefix_choice = Some(choice(&lib));
        let replacement = "b".repeat(64);
        let changed = if lib.custom[0].shortcut_entity.as_deref() == Some(replacement.as_str()) {
            "c".repeat(64)
        } else {
            replacement
        };
        lib.custom[0].shortcut_entity = Some(changed);
        assert_eq!(lib.custom[0].key(), key); // Same UI key, different stable entity.
        assert!(lib.take_prefix_choice(42, 9, true).is_none());
    }

    #[test]
    fn w35_central_history_requires_exact_live_child_and_issues_once() {
        let mut state = ShortcutLaunches::default();
        let lifetime = Arc::new(());
        let key = egui::Id::new("synthetic-entitled-nonsteam");
        let other = egui::Id::new("different-shortcut");
        let child = RunningShortcut { launch_id: 17, pid: 101, app_id: Some(1) };
        let live = |lease: &ShortcutRunLease| lease.live_with(|_| Some(303));
        assert!(!state.admit_launch_history(42, 9, key, child, live)); // failed/handleless
        let lease = ShortcutRunLease::new(42, 9, key, child, 303, &lifetime).unwrap();
        state.started_with_lease(key, child, Some(lease));
        assert!(!state.admit_launch_history(42, 10, key, child, live));
        assert!(!state.admit_launch_history(7, 9, key, child, live));
        assert!(!state.admit_launch_history(42, 9, other, child, live));
        assert!(!state.admit_launch_history(42, 9, key, RunningShortcut { pid: 102, ..child }, live));
        assert!(!state.admit_launch_history(42, 9, key, child, |_| false));
        assert!(state.admit_launch_history(42, 9, key, child, live));
        assert!(!state.admit_launch_history(42, 9, key, child, live));
        state.finished(key, child.launch_id, true);
        let next = RunningShortcut { launch_id: 18, ..child };
        let next_lease = ShortcutRunLease::new(42, 9, key, next, 303, &lifetime).unwrap();
        state.started_with_lease(key, next, Some(next_lease));
        assert!(!state.admit_launch_history(42, 9, key, child, live));
        assert!(state.admit_launch_history(42, 9, key, next, live));

        let mut ambiguous = ShortcutLaunches::default();
        ambiguous.started(other, RunningShortcut { launch_id: 16, pid: 102, app_id: None });
        let lease = ShortcutRunLease::new(42, 9, key, child, 303, &lifetime).unwrap();
        ambiguous.started_with_lease(key, child, Some(lease));
        assert!(!ambiguous.admit_launch_history(42, 9, key, child, live));
        assert!(ShortcutRunLease::new(42, 9, key, RunningShortcut { pid: 0, ..child }, 303, &lifetime).is_none());
    }

    #[test]
    fn importing_shortcuts_keeps_existing_entries_and_distinct_profiles() {
        let mut library = Library::default();
        let first = local::shortcuts::Shortcut {
            name: "First".into(), exe: "/games/shared".into(), start_dir: "/games/a".into(),
            launch_options: "--start".into(), app_id: 0x9000_1000, ..Default::default()
        };
        let second = local::shortcuts::Shortcut {
            name: "Second".into(), start_dir: "/games/b".into(), app_id: 0x9000_1001, ..first.clone()
        };
        assert_eq!(library.import_shortcuts(vec![first.clone()]), 1);
        let edited = local::shortcuts::Shortcut { name: "Edited".into(), start_dir: "/other".into(), ..first.clone() };
        assert_eq!(library.import_shortcuts(vec![edited]), 0);
        assert_eq!(library.import_shortcuts(vec![first, second.clone(), second]), 1);
        let saved: Saved = serde_json::from_str(&library.save().unwrap()).unwrap();
        assert_eq!(saved.custom.len(), 2);
        assert_eq!(saved.custom[0].name, "First");
        assert_eq!(saved.custom[0].start_dir, "/games/a");
        assert_eq!(saved.custom[1].start_dir, "/games/b");
        assert_eq!(saved.custom[1].steam_app_id, Some(0x9000_1001));
        assert_ne!(saved.custom[0].key(), saved.custom[1].key());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn shortcut_launch_tracks_pid_and_releases_it_after_exit() {
        let mut library = Library::default();
        let ctx = egui::Context::default();
        library.custom.push(CustomGame {
            exe: "/bin/sleep".into(), args: "1".into(), steam_app_id: Some(0x9000_1234), ..Default::default()
        });
        let key = library.custom[0].key();
        library.launch_shortcut(key, &ctx, None, None).unwrap();
        let launches = library.running_shortcuts();
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].app_id, Some(0x9000_1234));
        assert!(launches[0].pid > 1 && launches[0].launch_id > 0);
        assert!(library.launch_shortcut(key, &ctx, None, None).is_err());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !library.running_shortcuts().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(library.running_shortcuts().is_empty());
    }

    #[test]
    fn bp_program_creates_only_after_matching_owner_and_never_updates_an_existing_edit() {
        let mut lib = Library::default();
        lib.account = Some(42);
        let path = std::path::Path::new("test-program.exe");
        assert!(lib.add_bp_program(7, path).is_err());
        assert!(lib.custom.is_empty());
        let key = lib.add_bp_program(42, path).unwrap();
        assert_eq!(lib.custom[0].name, "test-program");
        assert_eq!(lib.custom[0].steam_app_id, None);
        assert_eq!(lib.custom[0].owner_account_id, Some(42));
        assert!(lib.add_bp_program(42, path).is_err());
        lib.editing_shortcut = Some((0, key));
        assert!(lib.add_bp_program(42, std::path::Path::new("another.exe")).is_err());
        assert_eq!(lib.custom.len(), 1);
        assert_eq!(lib.custom[0].key(), key);
    }

    #[test]
    fn shortcut_ranking_returns_real_indices_and_limits_id_aliases_to_current_owner() {
        let mut lib = Library::default();
        lib.account = Some(42);
        for (name, id, owner) in [("夜空星河", 221, 42), ("星河冒险", 222, 42), ("XH Classics", 223, 42), ("XH Private", 4242, 7)] {
            lib.custom.push(CustomGame { name: name.into(), exe: name.into(), steam_app_id: Some(id),
                owner_account_id: Some(owner), ..Default::default() });
        }
        lib.search = "xh".into();
        assert_eq!(lib.matching_shortcuts(), [2, 1, 0]);
        lib.search = "ID 222".into();
        assert_eq!(lib.matching_shortcuts(), [1]);
        lib.search = "4242".into();
        assert!(lib.matching_shortcuts().is_empty());
    }

    #[test]
    fn w28_shortcut_properties_compare_revision_and_publish_only_after_commit() {
        let mut library = Library::default();
        library.account = Some(7);
        let row = CustomGame { name: "Same title".into(), exe: "/synthetic/one.exe".into(),
            args: "--old".into(), owner_account_id: Some(7), ..Default::default() };
        let other = CustomGame { owner_account_id: Some(8), steam_app_id: Some(42), ..row.clone() };
        library.custom.extend([row.clone(), other.clone()]);
        let original = library.shortcut_property_draft(7, row.key()).unwrap();
        let mut changed = original.values.clone();
        changed.args.clear();
        changed.pin = Some("fixture-tool".into());
        let catalog = non_steam_runtime_catalog_from(true, [("fixture-tool".into(), "Fixture Tool".into())]);
        let missing_catalog = non_steam_runtime_catalog_from(true, std::iter::empty());
        assert!(library.commit_shortcut_properties_with_catalog(&original, changed.clone(), Some(&missing_catalog), |_, _| {
            panic!("changed pin absent from active catalog must not persist")
        }).is_err());
        assert!(library.commit_shortcut_properties_with_catalog(&original, changed.clone(), Some(&catalog), |_, _| Err("synthetic IO")).is_err());
        assert_eq!(library.shortcut_property_draft(7, row.key()), Some(original.clone()));
        assert_eq!(library.custom[1].property_values(), other.property_values());
        let key = library.commit_shortcut_properties_with_catalog(&original, changed.clone(), Some(&catalog), |before, after| {
            assert!(before.records.is_empty());
            assert_eq!(after.records.len(), 1);
            Ok(())
        }).unwrap();
        assert_ne!(key, row.key());
        assert!(library.shortcut_property_draft(7, row.key()).is_none());
        assert_eq!(library.shortcut_property_draft(7, key).unwrap().values, changed);
        assert!(library.commit_shortcut_properties(&original, original.values.clone()).is_err());
        library.account = Some(8);
        assert!(library.shortcut_property_draft(7, key).is_none());
        assert_eq!(library.resolve_shortcut_launch_by_key(other.key()).unwrap().launch_options, "--old");
        assert_eq!(library.resolve_shortcut_launch_by_key(other.key()).unwrap().compat_tool, None);
        // Simulate crash before deferred extension-state save: only a matching
        // original entity and owner are recovered from the persisted book.
        let mut recovered = Library::default();
        recovered.custom.extend([row, other.clone()]);
        recovered.shortcut_property_book = library.shortcut_property_book.clone();
        recovered.restore_shortcut_properties();
        assert_eq!(recovered.custom[0].key(), key);
        assert_eq!(recovered.custom[1].property_values(), other.property_values());
    }

    #[test]
    fn w52_shortcut_property_identical_legacy_recreate_rejects_stale_draft_before_persist() {
        let mut library = Library { account: Some(7), ..Default::default() };
        let add = || CustomGame { name: "Same title".into(), exe: "/synthetic/one.exe".into(),
            start_dir: "/synthetic/work".into(), args: "--fixture".into(), ..Default::default() };
        let first = library.save_shortcut(add()).unwrap();
        let key = library.custom[first].key();
        let original = library.shortcut_property_draft(7, key).unwrap();
        let stored = serde_json::to_string(&library.custom[first]).unwrap();
        let sibling = CustomGame { exe: "/synthetic/other.exe".into(), ..add() };
        library.save_shortcut(sibling).unwrap();
        library.custom.reverse();
        assert_eq!(library.shortcut_property_draft(7, key), Some(original.clone()));

        // Both managed mutations can occur between consecutive UI samples.
        library.custom.retain(|row| row.key() != key);
        let index = library.save_shortcut(add()).unwrap();
        let replacement = library.shortcut_property_draft(7, key).unwrap();
        assert_eq!((&replacement.entity, &replacement.fingerprint, replacement.revision, &replacement.values),
            (&original.entity, &original.fingerprint, original.revision, &original.values));
        assert_eq!(serde_json::to_string(&library.custom[index]).unwrap(), stored);
        let loaded: CustomGame = serde_json::from_str(&stored).unwrap();
        assert!(!replacement.same_instance(&loaded.property_draft(7)));
        assert!(!original.same_instance(&replacement));
        let mut edited = replacement.values.clone();
        edited.args.push_str("  --next \"literal value\"  ");
        assert!(library.commit_shortcut_properties_with(&original, edited.clone(), |_, _| {
            panic!("stale instance must not reach persistence");
        }).is_err());
        assert_eq!(library.shortcut_property_draft(7, key), Some(replacement.clone()));
        let key = library.commit_shortcut_properties_with(&replacement, edited.clone(), |_, _| Ok(())).unwrap();
        let after = library.shortcut_property_draft(7, key).unwrap();
        assert_eq!(after.values, edited);
        assert!(replacement.same_instance(&after));
    }

    #[test]
    fn w52_shortcut_property_save_keeps_exact_literals_and_canonical_duplicate_guard() {
        let mut library = Library::default();
        library.account = Some(7);
        let row = CustomGame { name: "  Synthetic title  ".into(),
            exe: "  \"/synthetic/one game.exe\"  ".into(), // exact reviewed literal
            start_dir: "  \"/synthetic/working dir\"  ".into(),
            args: "  --name \"old value\"  ".into(), owner_account_id: Some(7), ..Default::default() };
        let mut sibling = row.clone();
        sibling.name = "Another synthetic title".into();
        sibling.exe = "/synthetic/another game.exe".into();
        sibling.start_dir = "/synthetic/working dir".into();
        sibling.args = "  --name \"changed value\"  ".into();
        library.custom.extend([row.clone(), sibling]);
        let original = library.shortcut_property_draft(7, row.key()).unwrap();
        let mut changed = original.values.clone();
        changed.args = "  --name \"changed value\"  ".into();
        let key = library.commit_shortcut_properties_with(&original, changed.clone(), |_, after| {
            assert_eq!(after.records.values().next().unwrap().values, changed);
            Ok(())
        }).unwrap();
        let current = library.shortcut_property_draft(7, key).unwrap();
        assert_eq!(current.values, changed);
        assert_eq!(current.values.name.as_bytes(), row.name.as_bytes());
        assert_eq!(current.values.exe.as_bytes(), row.exe.as_bytes());
        assert_eq!(current.values.start_dir.as_bytes(), row.start_dir.as_bytes());
        for value in ["  \"/synthetic/another game.exe\"  ".to_owned(), "\"unclosed".to_owned()] {
            let mut invalid = current.values.clone(); invalid.exe = value;
            assert!(library.commit_shortcut_properties_with(&current, invalid, |_, _| panic!("must not persist invalid or duplicate")).is_err());
        }
        let mut too_long = current.values.clone(); too_long.args = "x".repeat(4097);
        assert_eq!(library.commit_shortcut_properties_with(&current, too_long, |_, _| panic!("must not persist too long")), Err(t!("Character limit")));
        assert_eq!(library.shortcut_property_draft(7, key), Some(current.clone()));
        let mut single = current.values.clone();
        single.exe = "  '/synthetic/unique game.exe'  ".into();
        single.start_dir = "  '/synthetic/working dir'  ".into();
        let single_key = library.commit_shortcut_properties_with(&current, single.clone(), |_, _| Ok(())).unwrap();
        assert_eq!(library.shortcut_property_draft(7, single_key).unwrap().values, single);
        let projected = library.resolve_shortcut_launch_by_key(single_key).unwrap();
        assert_eq!(projected.key, single_key);
        assert_eq!(projected.exe, "/synthetic/unique game.exe");
        assert_eq!(projected.start_dir, "/synthetic/working dir");
        assert_eq!(projected.launch_options, single.args);
    }

    #[test]
    fn w52_owned_shortcut_property_cover_normalizes_before_persist_and_keeps_identity() {
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join("synthetic cover.png");
        std::fs::write(&cover, b"\x89PNG\r\n\x1a\n").unwrap();
        let normalized = cover.to_string_lossy().into_owned();

        let mut library = Library::default();
        library.account = Some(7);
        let game = CustomGame {
            name: "Synthetic cover".into(),
            exe: "/synthetic/demo.exe".into(),
            owner_account_id: Some(7),
            ..Default::default()
        };
        let key = game.key();
        library.custom.push(game);
        let original = library.shortcut_property_draft(7, key).unwrap();
        let mut changed = original.values.clone();
        changed.cover = Some(Some(format!("  \"{normalized}\"  ")));

        assert_eq!(
            library.commit_shortcut_properties_with(&original, changed.clone(), |before, after| {
                assert!(before.records.is_empty());
                let record = &after.records[&original.entity];
                assert_eq!(record.values.cover, Some(Some(normalized.clone())));
                Err("synthetic persist failure")
            }),
            Err("synthetic persist failure")
        );
        assert_eq!(library.shortcut_property_draft(7, key), Some(original.clone()));
        assert_eq!(
            library.commit_shortcut_properties_with(&original, changed.clone(), |_, after| {
                assert_eq!(after.records[&original.entity].values.cover, Some(Some(normalized.clone())));
                Ok(())
            }),
            Ok(key)
        );
        let saved = library.shortcut_property_draft(7, key).unwrap();
        assert_eq!(saved.values.cover, Some(Some(normalized)));
        assert_eq!(saved.revision, original.revision + 1);
        assert_eq!(
            library.commit_shortcut_properties_with(&saved, changed, |_, _| panic!("normalized no-op must not persist")),
            Ok(key)
        );
        let mut clear = saved.values.clone();
        clear.cover = Some(None);
        assert!(library.commit_shortcut_properties_with(&original, clear.clone(), |_, _| panic!("stale draft must not persist")).is_err());
        assert_eq!(library.commit_shortcut_properties_with(&saved, clear, |_, _| Ok(())), Ok(key));
        assert_eq!(library.shortcut_property_draft(7, key).unwrap().values.cover, Some(None));
    }

    #[test]
    fn w28_property_book_compare_and_readback_uses_only_synthetic_directory() {
        let dir = tempfile::tempdir().unwrap();
        let before = ShortcutPropertyBook::read(dir.path()).unwrap();
        let mut after = before.clone();
        after.records.insert("synthetic".into(), ShortcutPropertyRecord {
            owner: 7, plugin: false, revision: 1, anchors: vec!["synthetic".into()],
            values: ShortcutPropertyValues { name: "fixture".into(), ..Default::default() },
        });
        before.commit(dir.path(), &after).unwrap();
        assert_eq!(ShortcutPropertyBook::read(dir.path()).unwrap(), after);
        assert!(before.commit(dir.path(), &before).is_err());
        assert_eq!(ShortcutPropertyBook::read(dir.path()).unwrap(), after);
    }

    #[test]
    fn shortcut_edits_keep_profiles_and_filter_original_indices() {
        let mut library = Library::default();
        let first = CustomGame { name: "First".into(), exe: "/one".into(), ..Default::default() };
        assert_eq!(library.save_shortcut(first), Ok(0));
        let next = CustomGame { name: "花生".into(), exe: "\"/sd/My Games/花生\"".into(), ..Default::default() };
        assert_eq!(library.save_shortcut(next), Ok(1));
        library.search = "huasheng".into();
        assert_eq!(library.matching_shortcuts(), [1]);
        let mut edited = library.custom[1].clone();
        assert_eq!(edited.exe, "/sd/My Games/花生");
        assert_eq!(edited.steam_app_id, None);
        library.editing_shortcut = Some((1, edited.key()));
        edited.start_dir = "data files".into();
        assert_eq!(library.save_shortcut(edited.clone()), Ok(1));
        assert!(library.save_shortcut(edited).is_err());
        assert_eq!(library.custom.len(), 2);
    }

    #[test]
    fn l05_08_shortcut_custom_cover_set_change_clear_and_missing_fallback() {
        let dir = std::env::temp_dir().join(format!("aurora-lib-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cover_a = dir.join("cover_a.png");
        let cover_b = dir.join("cover_b.webp");
        std::fs::write(&cover_a, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&cover_b, b"RIFF\x00\x00\x00\x00WEBP").unwrap();

        let mut library = Library::default();
        let game = CustomGame { name: "Demo".into(), exe: "/games/demo".into(), ..Default::default() };
        assert_eq!(library.save_shortcut(game), Ok(0));
        let key = library.custom[0].key();

        // Set custom cover
        let set = library.set_shortcut_cover(key, Some(&cover_a.to_string_lossy())).unwrap();
        assert_eq!(set, Some(cover_a.to_string_lossy().into_owned()));
        assert_eq!(library.custom[0].key(), key, "changing cover must not alter shortcut identity key");
        assert!(local::shortcuts::resolve_cover_url(library.custom[0].custom_cover.as_deref()).is_some());

        // Change custom cover
        let changed = library.set_shortcut_cover(key, Some(&cover_b.to_string_lossy())).unwrap();
        assert_eq!(changed, Some(cover_b.to_string_lossy().into_owned()));

        // Invalid relative / missing path is rejected and preserves previous cover
        assert!(library.set_shortcut_cover(key, Some("relative/bad.png")).is_err());
        assert_eq!(library.custom[0].custom_cover.as_deref(), Some(cover_b.to_string_lossy().as_ref()));

        // Missing file on disk falls back cleanly to None when resolving cover URL
        std::fs::remove_file(&cover_b).unwrap();
        assert_eq!(local::shortcuts::resolve_cover_url(library.custom[0].custom_cover.as_deref()), None);

        // Clear custom cover
        assert_eq!(library.set_shortcut_cover(key, None).unwrap(), None);
        assert_eq!(library.custom[0].custom_cover, None);

        // Persisted in Aurora local metadata only (Saved JSON roundtrip)
        library.set_shortcut_cover(key, Some(&cover_a.to_string_lossy())).unwrap();
        let json = serde_json::to_string(&library.custom).unwrap();
        let restored: Vec<CustomGame> = serde_json::from_str(&json).unwrap();
        assert_eq!(restored[0].custom_cover, Some(cover_a.to_string_lossy().into_owned()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_account_shortcut_isolation_and_legacy_migration() {
        let mut library = Library::default();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let egui = egui::Context::default();

        // Legacy saved payload without owner_account_id deserializes cleanly.
        let legacy_json = r#"{"custom":[
            {"name":"Legacy Unscoped","exe":"/games/legacy.sh"},
            {"name":"Legacy Imported A","exe":"/games/import_a.sh","steam_app_id":9001,"visible_import_owner":101}
        ]}"#;
        library.load(legacy_json);
        assert_eq!(library.custom.len(), 2);
        assert_eq!(library.custom[0].owner_account_id, None);
        assert_eq!(library.custom[1].owner_account_id, None);

        // First sign-in as Account A (101) claims unscoped legacy entries and preserves provenance.
        let mut state_a = client::State::default();
        let login_a = client::Event::LoggedIn { steam_id: 101, account: "acct_a".into() };
        state_a.apply(&login_a);
        let key_a_added;
        {
            let mut ctx = Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login_a, &mut ctx);
            assert_eq!(library.custom[0].owner_account_id, Some(101));
            assert_eq!(library.custom[1].owner_account_id, Some(101));
            assert_eq!(library.shortcut_count(), 2);
            assert_eq!(library.shortcut_rows(&ctx).len(), 2);

            let idx = library
                .save_shortcut(CustomGame { name: "A Exclusive".into(), exe: "/games/a_only.sh".into(), ..Default::default() })
                .unwrap();
            assert_eq!(library.custom[idx].owner_account_id, Some(101));
            key_a_added = library.custom[idx].key();
            assert_eq!(library.shortcut_count(), 3);
        }

        // Switch to Account B (202): Account A's shortcuts are invisible and cannot be launched, edited, or re-covered.
        let mut state_b = client::State::default();
        let login_b = client::Event::LoggedIn { steam_id: 202, account: "acct_b".into() };
        state_b.apply(&login_b);
        {
            let mut ctx = Ctx::new(&state_b, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login_b, &mut ctx);
            assert_eq!(library.shortcut_count(), 0);
            assert!(library.shortcut_rows(&ctx).is_empty());
            assert!(library.matching_shortcuts().is_empty());
            assert!(library.launch_shortcut(key_a_added, &egui, None, None).is_err());
            assert!(library.request_shortcut(key_a_added, &egui, &ctx).is_err());
            assert!(library.set_shortcut_cover(key_a_added, None).is_err());

            // Account B can add its own shortcut with the exact same exe path without colliding with Account A.
            let idx_b = library
                .save_shortcut(CustomGame { name: "B Copy".into(), exe: "/games/a_only.sh".into(), ..Default::default() })
                .unwrap();
            assert_eq!(library.custom[idx_b].owner_account_id, Some(202));
            assert_ne!(library.custom[idx_b].key(), key_a_added);
            assert_eq!(library.shortcut_count(), 1);
            assert_eq!(library.shortcut_rows(&ctx).len(), 1);
            assert_eq!(library.shortcut_rows(&ctx)[0].name, "B Copy");
        }

        // Logging out hides both accounts' scoped shortcuts.
        {
            let mut ctx = Ctx::new(&state_b, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&client::Event::LoggedOut { reason: String::new() }, &mut ctx);
            assert_eq!(library.account, None);
            assert_eq!(library.shortcut_count(), 0);
        }

        // Re-signing in as Account A restores only Account A's 3 shortcuts.
        {
            let mut ctx = Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login_a, &mut ctx);
            assert_eq!(library.shortcut_count(), 3);
            let names: Vec<String> = library.shortcut_rows(&ctx).into_iter().map(|r| r.name).collect();
            assert!(names.contains(&"Legacy Unscoped".to_string()));
            assert!(names.contains(&"A Exclusive".to_string()));
            assert!(!names.contains(&"B Copy".to_string()));
        }
    }

    // Exercise the actual account transition and desktop save sink, in memory,
    // with binary VDF inputs that only exist inside this test's TempDir.
    #[test]
    fn l05_09_shortcut_rename_round_trip_is_account_scoped_and_vdf_read_only() {
        const RAW_A: u32 = 91_050_901;
        const RAW_B: u32 = 91_050_902;
        const SAME_APP: u32 = 0x8d05_0901;

        fn vdf(name: &str) -> Vec<u8> {
            let mut bytes = b"\x00shortcuts\x00\x000\x00\x02appid\x00".to_vec();
            bytes.extend_from_slice(&SAME_APP.to_le_bytes());
            // Same program, cwd, arguments and AppID under two owners. No
            // executable or cover exists and the test never opens either.
            for (key, value) in [
                ("AppName", name),
                ("Exe", "/synthetic-l0509/never-run"),
                ("StartDir", "/synthetic-l0509"),
                ("LaunchOptions", "--synthetic-only"),
            ] {
                bytes.push(0x01);
                bytes.extend_from_slice(key.as_bytes());
                bytes.push(0);
                bytes.extend_from_slice(value.as_bytes());
                bytes.push(0);
            }
            bytes.extend_from_slice(&[0x08, 0x08, 0x08]);
            bytes
        }

        fn signed_in(raw: u32, name: &str) -> (client::State, client::Event) {
            let login = client::Event::LoggedIn {
                steam_id: model::account_to_steam_id(raw),
                account: name.into(),
            };
            let mut state = client::State::default();
            state.apply(&login);
            (state, login)
        }

        fn rename(library: &mut Library, index: usize, name: &str) {
            let mut edited = library.custom[index].clone();
            library.editing_shortcut = Some((index, edited.key()));
            edited.name = name.into();
            assert_eq!(library.save_shortcut(edited), Ok(index));
            library.editing_shortcut = None; // desktop add_dialog does this on success
        }

        fn saved_row(library: &Library, owner: SteamId) -> serde_json::Value {
            owner_payload(&library.save().unwrap(), owner)
        }

        fn owner_payload(payload: &str, owner: SteamId) -> serde_json::Value {
            let saved: serde_json::Value = serde_json::from_str(payload).unwrap();
            let mut found = saved["custom"].as_array().unwrap().iter().filter(|row| {
                row["owner_account_id"].as_u64() == Some(owner)
            });
            let row = found.next().expect("owner-scoped Aurora metadata");
            assert!(found.next().is_none(), "one shortcut per fixture owner");
            row.clone()
        }

        // The same "prefs" payload and RON codec used by SteamApp; only the
        // disk adapter is local to this test. This is not native app.ron's
        // enclosing map or an invocation of eframe's private FileStorage.
        struct PrivatePrefs(std::path::PathBuf, Option<String>);

        impl PrivatePrefs {
            fn open(path: &std::path::Path) -> Self {
                let value = match std::fs::read_to_string(path) {
                    Ok(value) => Some(value),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(error) => panic!("reading private prefs: {error}"),
                };
                Self(path.to_path_buf(), value)
            }
        }

        impl eframe::Storage for PrivatePrefs {
            fn get_string(&self, key: &str) -> Option<String> {
                assert_eq!(key, "prefs");
                self.1.clone()
            }

            fn set_string(&mut self, key: &str, value: String) {
                assert_eq!(key, "prefs");
                self.1 = Some(value);
            }

            fn remove_string(&mut self, key: &str) {
                assert_eq!(key, "prefs");
                self.1 = None;
            }

            fn flush(&mut self) {
                use std::io::Write as _;
                let payload = self.1.as_ref().expect("serialized prefs");
                let mut file = std::fs::File::create(&self.0).unwrap();
                file.write_all(payload.as_bytes()).unwrap();
                file.sync_all().unwrap();
            }
        }

        fn persist(library: &Library, path: &std::path::Path) -> Vec<u8> {
            use eframe::Storage as _;
            let mut storage = PrivatePrefs::open(path);
            let mut prefs: crate::app::Prefs = if storage.1.is_some() {
                eframe::get_value(&storage, "prefs").expect("decode before replacing")
            } else {
                crate::app::Prefs::default()
            };
            prefs.ext_data.insert("library".into(), library.save().unwrap());
            eframe::set_value(&mut storage, "prefs", &prefs);
            storage.flush();
            std::fs::read(path).unwrap()
        }

        fn read_library_payload(path: &std::path::Path) -> String {
            let storage = PrivatePrefs::open(path);
            let mut prefs: crate::app::Prefs =
                eframe::get_value(&storage, "prefs").expect("read the private RON payload");
            prefs.ext_data.remove("library").expect("stored Library payload")
        }

        #[cfg(unix)]
        fn file_key(path: &std::path::Path) -> (u64, u64) {
            use std::os::unix::fs::MetadataExt as _;
            let info = std::fs::symlink_metadata(path).unwrap();
            assert!(info.is_file() && !info.file_type().is_symlink());
            (info.dev(), info.ino())
        }

        #[cfg(unix)]
        let (_scratch, root) = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};

            // The Unix default is umask-dependent. Supply the owner-only
            // mode to mkdir itself, before any fixture files can be written.
            let parent = std::env::temp_dir().canonicalize().unwrap();
            let scratch = tempfile::Builder::new()
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in(&parent)
                .unwrap();
            let meta = std::fs::symlink_metadata(scratch.path()).unwrap();
            assert!(meta.is_dir() && !meta.file_type().is_symlink());
            assert_eq!(meta.permissions().mode() & 0o777, 0o700, "scratch root must be owner-only");
            #[cfg(target_os = "linux")]
            {
                // SAFETY: geteuid has no preconditions and never fails.
                assert_eq!(meta.uid(), unsafe { libc::geteuid() }, "scratch root must belong to this process");
            }

            let root = scratch.path().canonicalize().unwrap();
            assert_eq!(root.as_path(), scratch.path());
            assert_eq!(root.parent(), Some(parent.as_path()));
            let resolved = std::fs::symlink_metadata(&root).unwrap();
            assert_eq!((meta.dev(), meta.ino()), (resolved.dev(), resolved.ino()));
            (scratch, root)
        };
        #[cfg(not(unix))]
        let (_scratch, root) = {
            let scratch = tempfile::tempdir().unwrap();
            let root = scratch.path().canonicalize().unwrap();
            (scratch, root)
        };
        let path = |raw: u32| root.join("userdata").join(raw.to_string()).join("config/shortcuts.vdf");
        let a_file = path(RAW_A);
        let b_file = path(RAW_B);
        let a_bytes = vdf("Steam A - original");
        let b_bytes = vdf("Steam B - original");
        std::fs::create_dir_all(a_file.parent().unwrap()).unwrap();
        std::fs::write(&a_file, &a_bytes).unwrap();
        assert!(!b_file.exists());

        let (state_a, login_a) = signed_in(RAW_A, "synthetic_l0509_a");
        let (state_b, login_b) = signed_in(RAW_B, "synthetic_l0509_b");
        let (sink, _receipts) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(sink);
        let local = local::LocalState { steam_root: root.clone(), ..Default::default() };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut library = Library::default();
        let mut observe = |library: &mut Library, state: &client::State, login: Option<&client::Event>| {
            let mut ctx = Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            if let Some(event) = login {
                library.on_event(event, &mut ctx);
            }
            (library.shortcut_rows(&ctx), library.steam_shortcuts(&ctx))
        };

        let (rows, input) = observe(&mut library, &state_a, Some(&login_a));
        assert!(rows.is_empty());
        assert_eq!(input.len(), 1);
        assert_eq!((input[0].0.name.as_str(), input[0].0.app_id, input[0].1),
            ("Steam A - original", SAME_APP, true));
        assert_eq!(library.import_shortcuts(vec![input[0].0.clone()]), 1);
        rename(&mut library, 0, "Aurora A - local marker");
        let (rows, _) = observe(&mut library, &state_a, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Aurora A - local marker");
        let key_a = rows[0].key;
        let original_a = saved_row(&library, state_a.steam_id);

        // Leave a real desktop editor tuple open during the account edge.
        let open_a = library.custom[0].clone();
        library.editing_shortcut = Some((0, key_a));
        library.adding = Some(open_a.clone());
        library.custom_selected = Some(0);
        let (rows, candidates) = observe(&mut library, &state_b, Some(&login_b));
        assert!(rows.is_empty() && candidates.is_empty(),
            "B without its own VDF must not fall back to A");
        assert!(library.adding.is_none() && library.editing_shortcut.is_none()
            && library.custom_selected.is_none(), "retire A's editor on the account edge");
        assert!(!b_file.exists(), "B lookups do not create any Steam files");
        assert_eq!(saved_row(&library, state_a.steam_id), original_a);

        // Defense in depth: even if a stale desktop callback retained A's
        // index + key, the same production saver must refuse the other owner.
        let mut stale = open_a;
        stale.name = "must not replace A".into();
        library.editing_shortcut = Some((0, key_a));
        assert!(library.save_shortcut(stale).is_err());
        library.cancel_shortcut_dialogs();
        assert_eq!(saved_row(&library, state_a.steam_id), original_a);

        std::fs::create_dir_all(b_file.parent().unwrap()).unwrap();
        std::fs::write(&b_file, &b_bytes).unwrap();
        let (rows, input) = observe(&mut library, &state_b, None);
        assert!(rows.is_empty());
        assert_eq!(input.len(), 1);
        assert_eq!((input[0].0.name.as_str(), input[0].0.app_id, input[0].1),
            ("Steam B - original", SAME_APP, true),
            "import identity is owner-scoped even at identical program/args/AppID");
        assert_eq!(library.import_shortcuts(vec![input[0].0.clone()]), 1);
        let (rows, _) = observe(&mut library, &state_b, None);
        assert_eq!(rows.len(), 1);
        let key_b = rows[0].key;
        assert_ne!(key_b, key_a);
        let index_b = library.custom.iter().position(|game| game.key() == key_b).unwrap();
        let prefs_path = root.join("aurora-prefs-payload.ron");
        let initial_a = a_file.canonicalize().unwrap();
        let initial_b = b_file.canonicalize().unwrap();
        assert!(initial_a.starts_with(&root) && initial_b.starts_with(&root));
        assert_ne!(initial_a, initial_b);
        #[cfg(unix)]
        let vdf_ids = {
            let keys = (file_key(&a_file), file_key(&b_file));
            assert_ne!(keys.0, keys.1, "the VDF fixtures must be separate files");
            keys
        };
        let before = persist(&library, &prefs_path);
        assert_eq!(prefs_path.canonicalize().unwrap(), prefs_path);
        let seeded = read_library_payload(&prefs_path);
        assert_eq!(owner_payload(&seeded, state_a.steam_id), original_a);
        assert_eq!(owner_payload(&seeded, state_b.steam_id)["name"], "Steam B - original");
        #[cfg(unix)]
        let prefs_id = file_key(&prefs_path);
        rename(&mut library, index_b, "Aurora B - renamed");
        let (rows, input) = observe(&mut library, &state_b, None);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].key, rows[0].name.as_str()), (key_b, "Aurora B - renamed"));
        assert_eq!((input[0].0.name.as_str(), input[0].1), ("Steam B - original", false));
        let renamed_b = saved_row(&library, state_b.steam_id);
        assert_eq!(renamed_b["name"], "Aurora B - renamed");

        // Update the same writable Aurora payload. The VDF files are inputs,
        // not edit destinations, even though the two entries share the AppID.
        let after = persist(&library, &prefs_path);
        assert_ne!(before, after, "B rename must change the persisted payload");
        assert_eq!(prefs_path.canonicalize().unwrap(), prefs_path);

        #[cfg(unix)]
        assert_eq!(file_key(&prefs_path), prefs_id, "write the same private file");

        let (rows, input) = observe(&mut library, &state_a, Some(&login_a));
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].key, rows[0].name.as_str()), (key_a, "Aurora A - local marker"));
        assert_eq!(input.len(), 1);
        assert_eq!((input[0].0.name.as_str(), input[0].1), ("Steam A - original", false));
        assert_eq!(saved_row(&library, state_a.steam_id), original_a);
        assert_eq!(saved_row(&library, state_b.steam_id), renamed_b);
        // Drop the live Library. Restore the different instance from disk,
        // then exercise the same production owner transitions A -> B again.
        drop(library);
        let mut restored = Library::default();
        restored.load(&read_library_payload(&prefs_path));
        assert_eq!(restored.shortcut_count(), 0, "signed out: no owner's rows");
        assert_eq!(saved_row(&restored, state_a.steam_id), original_a);
        assert_eq!(saved_row(&restored, state_b.steam_id), renamed_b);
        let (rows, _) = observe(&mut restored, &state_a, Some(&login_a));
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].key, rows[0].name.as_str()), (key_a, "Aurora A - local marker"));
        let (rows, input) = observe(&mut restored, &state_b, Some(&login_b));
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].key, rows[0].name.as_str()), (key_b, "Aurora B - renamed"));
        assert_eq!(input.len(), 1);
        assert_eq!((input[0].0.name.as_str(), input[0].1), ("Steam B - original", false));
        assert_eq!(std::fs::read(&prefs_path).unwrap(), after, "owner reads do not update the fixture");
        assert_eq!(a_file.canonicalize().unwrap(), initial_a);
        assert_eq!(b_file.canonicalize().unwrap(), initial_b);
        #[cfg(unix)]
        assert_eq!((file_key(&a_file), file_key(&b_file)), vdf_ids);
        assert_eq!(std::fs::read(a_file).unwrap(), a_bytes);
        assert_eq!(std::fs::read(b_file).unwrap(), b_bytes);
    }

    #[test]
    fn w183_hidden_management_restores_without_online_commands_and_bumps_once() {
        let mut library = Library::default();
        library.account = Some(7);
        library.collections_base = Some((7, client::collections::Collections::default()));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { library.collection_owner = Some(7); }
        library.hidden.extend([10, 20]);
        let mut state = client::State::default();
        state.steam_id = 7;
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        let rev = library.collections_rev();
        assert!(!library.restore_managed_hidden(&mut ctx, 99, 10));
        assert!(library.restore_managed_hidden(&mut ctx, 7, 10));
        assert!(!library.restore_managed_hidden(&mut ctx, 7, 10));
        assert_eq!(library.collections_rev(), rev.wrapping_add(1));
        assert_eq!(library.managed_hidden(7, 7), Some(&[20].into_iter().collect()));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn game_page_requests_family_again_after_account_switch() {
        let mut library = Library::default();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let egui = egui::Context::default();

        for steam_id in [20, 30] {
            let mut state = client::State::default();
            let login = client::Event::LoggedIn { steam_id, account: steam_id.to_string() };
            state.apply(&login);
            state.apply(&client::Event::Link(client::Link::Online));
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if steam_id == 30 {
                library.selected = Some(620);
                library.dialog = Some(Dialog::Uninstall);
                library.pending = Some("resetargs".into());
                library.menu_request = Some((620, MenuAct::Uninstall));
                library.importing = Some((20, Vec::new()));
            }
            library.on_event(&login, &mut ctx);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            assert!(library.selected.is_none() && library.dialog.is_none() && library.pending.is_none()
                && library.menu_request.is_none() && library.importing.is_none());
            for _ in 0..2 {
                let mut frame = egui.run_ui(egui::RawInput::default(), |ui| library.family_line(ui, &theme, &mut ctx, 620));
                frame.textures_delta.clear();
            }
            let mut loads = 0;
            while let Ok(command) = commands.try_recv() {
                if matches!(command, Command::LoadFamily { .. }) {
                    loads += 1;
                }
            }
            assert_eq!(loads, 1, "account {steam_id}");
        }
    }

    #[test]
    fn family_preference_disconnect_releases_waiters_without_replaying_a_write() {
        let mut library = Library::default();
        let mut state = client::State::default();
        state.steam_id = 20;
        let local = local::LocalState::default();
        let theme = Theme::default();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        for link in [client::Link::Reconnecting { attempt: 1, retry_in: 2 }, client::Link::Offline] {
            let stale = library.next_preferred_copy_id();
            library.preferred_copy = Some((620, Some(30)));
            library.pending_preferred_copy = Some(stale);
            library.family_loading = true;
            library.on_event(&client::Event::Link(link), &mut ctx);
            assert!(!library.family_loading && library.pending_preferred_copy.is_none() && library.preferred_copy.is_none());
            library.on_event(&client::Event::Link(client::Link::Online), &mut ctx);
            library.load_family(&ctx);
            library.load_family(&ctx);
            assert!(matches!(commands.try_recv(), Ok(Command::LoadFamily { .. })));
            assert!(commands.try_recv().is_err());

            let fresh = library.next_preferred_copy_id();
            assert_ne!(stale, fresh);
            library.pending_preferred_copy = Some(fresh);
            for request_id in [stale, fresh | (1_u64 << 63)] {
                library.on_event(&client::Event::PreferredCopyChanged {
                    request_id, steam_id: 20, family_id: 5, app_id: 620, lender: 30, result: Ok(()),
                }, &mut ctx);
            }
            assert_eq!(library.pending_preferred_copy, Some(fresh));
        }
        library.preferred_copy_request_id = u64::MAX >> 1;
        assert_eq!(library.next_preferred_copy_id(), 1);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn rejected_preferred_copy_keeps_selection_and_reports_the_error() {
        let mut library = Library {
            preferred_copy: Some((620, Some(30))),
            pending_preferred_copy: Some(1),
            ..Default::default()
        };
        let mut state = client::State::default();
        state.steam_id = 20;
        let local = local::LocalState::default();
        let theme = Theme::default();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        library.on_event(&client::Event::PreferredCopyChanged {
            request_id: 1, steam_id: 20, family_id: 5, app_id: 620, lender: 30,
            result: Err("COPY_REJECTED".into()),
        }, &mut ctx);

        assert_eq!(library.preferred_copy, Some((620, Some(30))));
        assert_eq!(library.pending_preferred_copy, None);
        assert!(matches!(actions.as_slice(), [extensions::Action::Toast(message)] if message.contains("COPY_REJECTED")));
    }

    #[test]
    fn w181_discovery_hides_previous_account_during_switch() {
        let mut lib = Library::default();
        lib.account = Some(42);
        assert_eq!(lib.bp_shortcut_count_for(42), Some(0));
        assert_eq!(lib.bp_shortcut_count_for(43), None);
        assert_eq!(lib.bp_shortcut_count_for(0), None);
    }

    #[test]
    fn w27_discovery_reader_distinguishes_scoped_absence_from_failed_refresh() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("userdata/42/config");
        let b = root.path().join("userdata/43/config");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        // Never reads another account if the selected VDF is absent.
        std::fs::write(b.join("shortcuts.vdf"), b"broken fixture").unwrap();
        assert_eq!(local::shortcuts::load_account_discovery(root.path(), 42), Ok(Vec::new()));
        assert!(local::shortcuts::load_account_discovery(root.path(), 43).is_err());
        assert!(local::shortcuts::load_account_discovery(root.path(), 0).is_err());
        std::fs::write(a.join("shortcuts.vdf"), b"\x00shortcuts\x00\x08\x08").unwrap();
        assert_eq!(local::shortcuts::load_account_discovery(root.path(), 42), Ok(Vec::new()));
        std::fs::write(a.join("shortcuts.vdf"), b"\x00shortcuts\x00\x01").unwrap();
        assert!(local::shortcuts::load_account_discovery(root.path(), 42).is_err());
    }

    #[test]
    fn w29_collection_shortcut_identity_keeps_owner_source_and_import_generation() {
        use client::collections::member_identity::{Member, ShortcutSource};
        let mut lib = Library::default();
        lib.account = Some(41);
        let input = local::shortcuts::Shortcut { app_id: 0x8000_0011, name: "Same".into(),
            exe: "/fixture/one".into(), ..Default::default() };
        assert_eq!(lib.import_shortcuts(vec![input.clone()]), 1);
        let first = lib.collection_shortcut_members(41);
        assert_eq!(first.len(), 1);
        assert!(matches!(&first[0].member, Member::Shortcut { owner: 41, source: ShortcutSource::UserImport, .. }));
        assert!(lib.collection_shortcut_members(42).is_empty());
        lib.custom.clear();
        assert_eq!(lib.import_shortcuts(vec![input]), 1);
        assert_ne!(lib.collection_shortcut_members(41)[0].member, first[0].member);

        let mut a = PluginShortcutEntry { owner: 41,
            shortcut: local::shortcuts::Shortcut { app_id: 0x8000_0022, name: "Same".into(),
                exe: "/fixture/plugin".into(), ..Default::default() },
            origin: local::shortcuts::ShortcutOrigin::Plugin { source_plugin: "publisher-a".into(),
                desktop_entry: "entry-a".into() } };
        let first_id = Library::plugin_property_identity(&a).0;
        a.shortcut.name = "Renamed".into();
        a.shortcut.exe = "/fixture/updated".into();
        assert_eq!(Library::plugin_property_identity(&a).0, first_id);
        a.origin = local::shortcuts::ShortcutOrigin::Plugin { source_plugin: "publisher-b".into(),
            desktop_entry: "entry-a".into() };
        assert_ne!(Library::plugin_property_identity(&a).0, first_id);
        a.origin = local::shortcuts::ShortcutOrigin::Plugin { source_plugin: "publisher-a".into(),
            desktop_entry: "entry-b".into() };
        assert_ne!(Library::plugin_property_identity(&a).0, first_id);
    }

    #[test]
    fn w27_import_revision_tracks_same_count_edit_but_not_foreign_owner() {
        let mut library = Library::default();
        library.account = Some(42);
        library.custom.push(CustomGame { owner_account_id: Some(42),
            exe: "/fixture/a".into(), args: "--one".into(), ..Default::default() });
        library.custom.push(CustomGame { owner_account_id: Some(43),
            exe: "/fixture/b".into(), args: "--one".into(), ..Default::default() });
        let before = library.shortcut_discovery_revision_for_owner(42);
        library.custom[1].args = "--two".into();
        assert_eq!(before, library.shortcut_discovery_revision_for_owner(42));
        library.custom[0].args = "--two".into();
        assert_ne!(before, library.shortcut_discovery_revision_for_owner(42));
        let after = library.shortcut_discovery_revision_for_owner(42);
        library.custom[0].name = "renamed".into();
        assert_eq!(after, library.shortcut_discovery_revision_for_owner(42));
    }

    #[test]
    fn w27_background_match_keeps_authoritative_id_and_launch_identity_rules() {
        let game = CustomGame { steam_app_id: Some(99), exe: "/fixture/game".into(),
            start_dir: "/fixture".into(), args: "--one".into(), ..Default::default() };
        let same_id = local::shortcuts::Shortcut { app_id: 99, exe: "/fixture/renamed".into(), ..Default::default() };
        let same_launch = local::shortcuts::Shortcut { app_id: 0, exe: game.exe.clone(),
            start_dir: game.start_dir.clone(), launch_options: game.args.clone(), ..Default::default() };
        let distinct_id = local::shortcuts::Shortcut { app_id: 100, ..same_launch.clone() };
        let distinct_args = local::shortcuts::Shortcut { launch_options: "--two".into(), ..same_launch.clone() };
        let rows = vec![same_id, same_launch, distinct_id, distinct_args];
        let expected: Vec<_> = rows.iter().map(|s| !game.already_imported(s)).collect();
        let classified = ShortcutDiscoveryMatches { rows: vec![(game.steam_app_id,
            game.exe, game.start_dir, game.args)] }.classify(rows);
        assert_eq!(classified.into_iter().map(|(_, new)| new).collect::<Vec<_>>(), expected);
        assert_eq!(expected, vec![false, false, true, true]);
    }

    #[test]
    fn w181_shortcuts_discovery_lists_only_new_visible_metadata() {
        let shortcut = |id, name: &str, hidden| local::shortcuts::Shortcut {
            app_id: id, name: name.into(), hidden, exe: "never-dispatched".into(),
            ..Default::default()
        };
        let rows = bp_discovered_shortcuts(vec![(shortcut(1,"Game",false),true),
            (shortcut(1,"Duplicate",false),true),(shortcut(2,"Hidden",true),true),
            (shortcut(3,"Already imported",false),false),(shortcut(4,"   ",false),true)]);
        assert_eq!(rows, vec![(1, "Game".to_owned())]);
    }

    #[test]
    fn w185_same_name_static_and_readonly_capabilities_follow_cloud_id_and_owner() {
        let mut lib = Library::default();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 42;
        state.account = "fixture".into();
        lib.account = Some(42);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { lib.collection_owner = Some(42); }
        lib.collections_loaded = true;
        lib.collections_base = Some((42, [("uc-a".into(), client::collections::Entry {
            name: "shared".into(), games: [10].into_iter().collect(),
        })].into_iter().collect()));
        lib.collections = vec![
            Collection { name: "shared".into(), steam_id: Some("uc-a".into()), games: [999].into_iter().collect() },
            Collection { name: "shared".into(), steam_id: Some("uc-b".into()), games: [11].into_iter().collect() },
            Collection { name: "shared".into(), steam_id: None, games: [12].into_iter().collect() },
        ];
        let rows = lib.bp_account_collection_rows(&state);
        assert_eq!(rows.len(), 3);
        // The final bool denotes confirmed provenance, never mutation permission.
        assert!(rows[0].3 && !rows[1].3 && !rows[2].3);
        assert_ne!(rows[0].0, rows[2].0);
        assert_eq!(rows[0].2, [10].into_iter().collect());
        assert_eq!(rows[1].2, [11].into_iter().collect());
        assert_eq!(rows[2].0, lib.bp_account_collection_rows(&state)[2].0);
        state.steam_id = 43;
        assert!(lib.bp_account_collection_rows(&state).is_empty());
    }

    #[test]
    fn w185_static_membership_snapshot_is_read_only_and_account_scoped() {
        let mut library = Library::default();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 42;
        state.account = "A".into();
        library.account = Some(42);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { library.collection_owner = Some(42); }
        library.collections_loaded = true;
        let entry = client::collections::Entry { name: "Cloud".into(), games: BTreeSet::new() };
        let base = client::collections::Collections::from([("uc-1".into(), entry)]);
        library.collections_base = Some((42, base.clone()));
        // An older local edit must not appear as acknowledged account data.
        library.collections.push(Collection { name: "Local only".into(), games: [10].into_iter().collect(), steam_id: Some("uc-1".into()) });
        assert_eq!(library.bp_steam_static_rows(&state, 10), vec![("uc-1".into(), "Cloud".into(), false)]);
        state.steam_id = 41;
        assert!(library.bp_steam_static_rows(&state, 10).is_empty());
        state.steam_id = 42;
        state.account = "demo".into();
        assert!(library.bp_steam_static_rows(&state, 10).is_empty());
    }

    #[test]
    fn steam_collections_button_opens_overview_and_drops_dragged_games() {
        use crate::theme_renderer::LibraryHost as _;
        let ctx = egui::Context::default();
        let mut library = Library::default();
        library.selected = Some(42);
        library.collections.push(Collection { name: "My collection".into(), games: BTreeSet::new(), steam_id: None });

        // Clicking the Collections button opens the Your Collections view and clears game selection.
        library.toggle_collections_overview();
        assert_eq!(library.collections_view, Some(CollectionsView::Overview));
        assert!(library.is_collections_open());
        assert!(library.is_detail_open());
        assert_eq!(library.selected, None);

        // Dragging a game over a drop zone and releasing drops that game.
        library.dragging_game = Some((620, "Portal 2".into()));
        let zone = Rect::from_min_size(pos2(20.0, 20.0), vec2(200.0, 200.0));
        let mut dropped = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 400.0))),
            events: vec![
                egui::Event::PointerMoved(pos2(80.0, 80.0)),
                egui::Event::PointerButton { pos: pos2(80.0, 80.0), button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
            ],
            ..Default::default()
        }, |ui| {
            let (hovered, id) = library.check_drop_on_rect(ui, zone);
            assert!(hovered);
            dropped = id;
        });
        out.textures_delta.clear();
        assert_eq!(dropped, Some(620));
        assert!(library.dragging_game.is_none());

        // Clicking Home closes the collections view.
        library.return_home();
        assert_eq!(library.collections_view, None);
        assert!(!library.is_collections_open());
    }

    #[test]
    fn sidebar_filters_and_collections_align_with_installed_and_star() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let theme = Theme::default();
        let width = 256.0;
        let gap = 6.0;
        let mut top_rects = [Rect::NOTHING; 4];
        let mut filters_rect = Rect::NOTHING;
        let mut collections_rect = Rect::NOTHING;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 200.0))), ..Default::default() },
            |ui| {
                let top_labels = ["All", "Installed", icons::STAR, "Played"];
                let filters_label = format!("{}  Filters", icons::FUNNEL);
                let collections_label = format!("{}  Collections", icons::GRID);
                let top_nat = [
                    w::chip_width(ui, top_labels[0]),
                    w::chip_width(ui, top_labels[1]),
                    w::chip_width(ui, top_labels[2]),
                    w::chip_width(ui, top_labels[3]),
                ];
                let bottom_nat = [w::chip_width(ui, &filters_label), w::chip_width(ui, &collections_label)];
                let (tw, bw) = sidebar_filter_widths(top_nat, Some(bottom_nat), width, gap);
                let tw = tw.expect("top row fits");
                let [fw, cw] = bw.expect("bottom row aligns");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(gap, gap);
                    for (i, label) in top_labels.into_iter().enumerate() {
                        top_rects[i] = w::wide_chip(ui, &theme, label, false, tw[i]).rect;
                    }
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(gap, gap);
                    filters_rect = w::wide_chip(ui, &theme, &filters_label, false, fw).rect;
                    collections_rect = w::wide_chip(ui, &theme, &collections_label, false, cw).rect;
                });
            },
        );
        out.textures_delta.clear();
        assert!((filters_rect.left() - top_rects[0].left()).abs() < 0.5);
        assert!((filters_rect.right() - top_rects[1].right()).abs() < 0.5);
        assert!((collections_rect.left() - top_rects[2].left()).abs() < 0.5);
        assert!((collections_rect.right() - top_rects[3].right()).abs() < 0.5);
    }

    #[test]
    fn steam_featured_pane_and_text_follow_theme_roles_and_stay_inside_card() {
        let ctx = egui::Context::default();
        let mut theme = Theme::default();
        theme.raised = Color32::from_rgb(50, 54, 48);
        theme.text = Color32::LIGHT_GREEN;
        theme.text_dim = Color32::YELLOW;
        let bar = Rect::from_min_size(pos2(0.0, 0.0), vec2(150.0, 92.0));
        let button = Rect::from_min_size(pos2(8.0, 15.0), vec2(62.0, 62.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))), ..Default::default() }, |ui| {
            paint_featured_pane(ui, &theme, bar, 2);
            paint_featured_playtime(ui, &theme, bar, button, "123456 hours", Some("Last two weeks: 123 hours"));
        });
        output.textures_delta.clear();
        assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == theme.raised.gamma_multiply(225.0 / 255.0))), "pane ignores theme surface");
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                assert!(shape.clip_rect.right() <= bar.right() && shape.clip_rect.bottom() <= bar.bottom(), "playtime text escapes card: {:?}", shape.clip_rect);
                if text.galley.job.text.starts_with("Total:") {
                    assert!(text.galley.job.sections.iter().all(|section| section.format.color == theme.text), "total ignores theme text");
                }
            }
        }
    }

    #[test]
    fn sidebar_date_groups_cover_recent_months_years_and_missing_history() {
        // 20 November 2026, UTC.
        let now = 1_795_132_800;
        let group = |played| played_group(played, false, Some(now), Some);
        assert_eq!(group(Some(now - 1)), PlayedGroup::Recent);
        assert_eq!(group(Some(now - PLAYTIME_TWO_WEEKS)), PlayedGroup::Month(std::cmp::Reverse((2026, 11))));
        assert_eq!(group(Some(1_791_504_000)), PlayedGroup::Month(std::cmp::Reverse((2026, 10))));
        assert_eq!(group(Some(1_767_139_200)), PlayedGroup::Month(std::cmp::Reverse((2025, 12))));
        assert_eq!(played_group(None, true, Some(now), Some), PlayedGroup::Never);
        assert_eq!(group(None), PlayedGroup::Unknown);
        assert_eq!(group(Some(0)), PlayedGroup::Unknown);
        assert_eq!(group(Some(now + 1)), PlayedGroup::Unknown);
        assert_eq!(played_group(Some(now - 1), false, None, Some), PlayedGroup::Unknown);
        let mut groups = vec![PlayedGroup::Unknown, PlayedGroup::Never, group(Some(1_767_139_200)),
            PlayedGroup::Recent, group(Some(1_791_504_000))];
        groups.sort();
        assert_eq!(groups, vec![PlayedGroup::Recent, PlayedGroup::Month(std::cmp::Reverse((2026, 10))),
            PlayedGroup::Month(std::cmp::Reverse((2025, 12))), PlayedGroup::Never, PlayedGroup::Unknown]);
    }

    #[test]
    fn shelf_relative_day_uses_each_instant_local_date() {
        let midnight = 21 * 86_400;
        assert_eq!(local_playtime_days_ago(midnight - 60, midnight + 60, Some), Some(1));
        assert_eq!(local_playtime_days_ago(midnight - 60, midnight + 60, |t| t.checked_sub(5 * 3600)), Some(0));
        let dst = |t: u64| t.checked_add(if t < midnight { 3600 } else { 7200 });
        assert_eq!(local_playtime_days_ago(midnight - 4000, midnight + 60, dst), Some(1));
        assert_eq!(local_playtime_days_ago(midnight + 1, midnight, Some), None);
        assert_eq!(local_playtime_days_ago(midnight - 1, midnight, |_| None), None);
    }

    #[test]
    fn featured_two_weeks_needs_a_current_unique_window_not_a_zero_sentinel() {
        let now = 1_795_132_800;
        let game = |app_id, playtime_2weeks, last_played| model::PlayerGame {
            app_id, playtime_2weeks, last_played, ..Default::default()
        };
        let good = game(17, 123, Some(now - 30));
        let recent_playtime_minutes_at = |rows: &[model::PlayerGame], id, observed, now, elapsed|
            recent_playtime_window_at(rows, id, observed, now, elapsed).map(|(minutes, _)| minutes);
        assert_eq!(recent_playtime_window_at(&[game(17, 90, Some(now - PLAYTIME_TWO_WEEKS + 1))], 17, now, now, 0), Some((90, 1)));
        assert_eq!(recent_playtime_minutes_at(&[good.clone(), game(18, 999, None)], 17, now, now + 5, 5), Some(123));
        assert_eq!(recent_playtime_minutes_at(&[good.clone()], 18, now, now, 0), None);
        assert_eq!(recent_playtime_minutes_at(&[good.clone(), good.clone()], 17, now, now, 0), None);
        assert_eq!(recent_playtime_minutes_at(&[game(17, 0, None)], 17, now, now, 0), None);
        assert_eq!(recent_playtime_minutes_at(&[game(17, 90, Some(now + 1))], 17, now, now, 0), None);
        assert_eq!(recent_playtime_minutes_at(&[game(17, 90, Some(now - PLAYTIME_TWO_WEEKS))], 17, now, now, 0), None);
        assert_eq!(recent_playtime_minutes_at(&[good.clone()], 17, now, now + RECENT_HISTORY_MAX_AGE, RECENT_HISTORY_MAX_AGE), None);
        assert_eq!(recent_playtime_minutes_at(&[good.clone()], 17, now, now - 1, 1), None);
        assert_eq!(recent_playtime_minutes_at(&[good], 17, now, now + 20, 1), None);
    }

    #[test]
    fn recent_shelf_merges_partial_account_history_with_local_games() {
        let merged = merge_recent_games(
            [(1, "Account name".into(), 100), (2, "Account only".into(), 300)],
            [(1, "Local name".into(), 200), (3, "Local only".into(), 250)],
        );
        assert_eq!(merged, vec![
            (2, "Account only".into(), 300),
            (3, "Local only".into(), 250),
            (1, "Account name".into(), 200),
        ]);
    }

    #[test]
    fn w52_auto_update_four_stored_modes_and_legacy_unknown_roundtrip() {
        for (mode, off, on) in [
            (0,false,true),(1,false,false),(2,true,true),(3,true,true),(255,false,false)
        ] {
            assert_eq!(Library::automatic_update_intent(mode,false),off);
            assert_eq!(Library::automatic_update_intent(mode,true),on);
            let json=format!(r#"{{"games":{{"42":{{"auto_update":{mode}}}}}}}"#);
            let old: Saved=serde_json::from_str(&json).unwrap();
            assert_eq!(old.games[&42].auto_update,mode);
            let round:Saved=serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
            assert_eq!(round.games[&42].auto_update,mode);
        }
        let mut lib=Library::default();
        for mode in [0,1,2,3] {
            lib.set_game_auto_update(42,mode);
            assert_eq!(lib.game_manage_snapshot(42).auto_update,mode);
        }
        lib.set_game_auto_update(42,255);
        assert_eq!(lib.game_manage_snapshot(42).auto_update,3);
    }

    #[test]
    fn w52_download_default_migration_separates_intent_from_hard_gate_and_reread() {
        let legacy: Saved = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.default_auto_updates, None);
        for gate in [false, true] {
            let mut lib = Library::default();
            lib.restore_update_preferences(&legacy, gate);
            assert_eq!(lib.global_update_default_review().automatic, gate);
            for inherited in [false, true] {
                let reviewed = lib.global_update_default_review();
                assert!(lib.compare_global_update_default(reviewed, inherited));
                let persisted: Saved = serde_json::from_str(&serde_json::to_string(
                    &Saved { default_auto_updates: Some(inherited), ..Default::default() }).unwrap()).unwrap();
                let old_review = lib.global_update_default_review();
                lib.restore_update_preferences(&persisted, gate);
                assert_eq!(lib.global_update_default_review().automatic, inherited);
                assert!(!lib.compare_global_update_default(old_review, !inherited));
                for mode in [0, 1, 2, 3, 255] {
                    let expected = gate && match mode { 0 => inherited, 2 | 3 => true, _ => false };
                    assert_eq!(Library::automatic_update_admitted(gate, mode, inherited), expected);
                }
            }
            let revision = lib.auto_update_revision;
            lib.set_game_auto_update(42, 0);
            assert_eq!(lib.auto_update_revision, revision);
            lib.set_game_auto_update(42, 2);
            assert_ne!(lib.auto_update_revision, revision);
            let next = lib.auto_update_revision;
            lib.set_game_auto_update(42, 2);
            assert_eq!(lib.auto_update_revision, next);
        }
    }

    fn fixture_update_rules() -> AutoUpdateRules {
        AutoUpdateRules { owner: 17, epoch: 10, gate: true, inherited: true,
            window: Some((23, 7)), per_game_revision: 0 }
    }

    #[test]
    fn w52_download_schedule_scans_once_on_ready_window_change_deadline_or_epoch() {
        use std::time::{Duration, SystemTime};
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(200_000);
        let later = now + Duration::from_secs(40 * 60);
        let mut scheduler = AutoUpdateSchedule::default();
        let changed_then_scanned = |schedule: &mut AutoUpdateSchedule, rules, at| {
            assert!(!schedule.should_scan(Some(rules), at, false), "do not outrun the existing gate publisher");
            assert!(schedule.pending_scan);
            assert!(schedule.should_scan(Some(rules), at, false));
            assert!(!schedule.pending_scan);
            assert!(!schedule.should_scan(Some(rules), at, false));
        };
        let original = fixture_update_rules();
        assert!(!scheduler.should_scan(None, now, false));
        changed_then_scanned(&mut scheduler, original, now);
        scheduler.deadline = Some(later);
        assert_eq!(scheduler.wait(Some(original), now), Some(Duration::from_secs(40 * 60)));
        assert!(!scheduler.should_scan(Some(original), now, false));
        let expanded = AutoUpdateRules { window: Some((21, 7)), ..original };
        assert!(scheduler.wait(Some(expanded), now).is_none());
        changed_then_scanned(&mut scheduler, expanded, now);
        assert!(scheduler.deadline.is_none());
        for _ in 0..100 {
            assert!(!scheduler.should_scan(Some(expanded), now, false));
        }
        let equal = AutoUpdateRules { window: Some((23, 23)), ..expanded };
        changed_then_scanned(&mut scheduler, equal, now);
        assert_eq!(super::super::downloads::next_update_check((23, 23), "22:20", 60), None);
        assert!(!scheduler.should_scan(Some(equal), later, false));
        changed_then_scanned(&mut scheduler, expanded, later);
        // Same configured window, old due time reached: consume once.
        scheduler.deadline = Some(later);
        assert!(scheduler.should_scan(Some(expanded), later, false));
        assert!(!scheduler.should_scan(Some(expanded), later, false));
        // A backward wall-clock jump retires the old bounded deadline.
        scheduler.deadline = Some(later + Duration::from_secs(3600));
        assert!(scheduler.should_scan(Some(expanded), now, false));
        assert!(scheduler.deadline.is_none());
        let manual_default = AutoUpdateRules { inherited: false, ..expanded };
        changed_then_scanned(&mut scheduler, manual_default, now);
        let changed_app = AutoUpdateRules { per_game_revision: 1, ..manual_default };
        changed_then_scanned(&mut scheduler, changed_app, now);
        scheduler.deadline = Some(later);
        assert!(!scheduler.should_scan(None, now, false));
        assert!(scheduler.wait(Some(changed_app), now).is_none());
        let recovered = AutoUpdateRules { epoch: 11, ..changed_app };
        changed_then_scanned(&mut scheduler, recovered, now);
        let other = AutoUpdateRules { owner: 18, epoch: 12, ..recovered };
        changed_then_scanned(&mut scheduler, other, now);
        let blocked = AutoUpdateRules { gate: false, ..other };
        assert!(!scheduler.should_scan(Some(blocked), now, true));
        assert!(!scheduler.should_scan(Some(blocked), later, false));
        changed_then_scanned(&mut scheduler, other, now);
        assert!(scheduler.should_scan(Some(other), now, true), "retain existing Apps/GameStopped triggers");
        assert!(!scheduler.should_scan(Some(other), now, false));
        for (hm, allowed) in [("22:59", false), ("23:00", true), ("00:00", true),
            ("06:59", true), ("07:00", false), ("--:--", false)]
        {
            assert_eq!(super::super::downloads::admits_update(Some((23, 7)), hm), allowed);
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w52_download_preferences_do_not_turn_a_manual_command_into_automatic() {
        // No installed copy or Steam actor. A configured language avoids
        // even a Steam UI language read; the sink receives only an in-memory command.
        let mut lib = Library::default();
        lib.flags = Some(std::sync::Arc::new(std::sync::Mutex::new(super::super::settings::AppFlags {
            auto_updates: false, ..Default::default()
        })));
        assert!(lib.compare_global_update_default(lib.global_update_default_review(), true));
        lib.games.entry(42).or_default().language = "english".into();
        lib.set_game_auto_update(42, 2);
        let state = client::State::default();
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.auto_update(&mut ctx);
        assert!(commands.try_recv().is_err());
        lib.queue_install(&mut ctx, 42, Some("synthetic-library".into()));
        assert!(matches!(commands.try_recv(), Ok(Command::Install(request)) if request.app_id == 42));
        assert!(commands.try_recv().is_err());
        assert!(!lib.flags.as_ref().unwrap().lock().unwrap().auto_updates);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_update_rule_owners_revoke_only_unadmitted_inherited_or_explicit_offers() {
        use client::download::auto_guard::Release;
        let mut lib = Library::default();
        let release = Some(Release { branch: "public".into(), build_id: 42 });
        let review = lib.global_update_default_review();
        assert!(lib.compare_global_update_default(review, true));
        lib.set_game_auto_update(2, 2); // explicit allow despite default-off
        lib.set_game_auto_update(3, 3);
        let inherited = lib.auto_queued.publish(17, 10, 1, release.clone()).unwrap();
        let explicit = lib.auto_queued.publish(17, 10, 2, release.clone()).unwrap();
        let other = lib.auto_queued.publish(17, 10, 3, release.clone()).unwrap();
        let review = lib.global_update_default_review();
        assert!(lib.compare_global_update_default(review, false));
        assert!(!lib.auto_queued.seen(1, &release));
        assert!(lib.auto_queued.seen(2, &release));
        assert!(lib.auto_queued.seen(3, &release));
        lib.set_game_auto_update(2, 0); // now inherits the launch-only default
        assert!(!lib.auto_queued.seen(2, &release));
        lib.set_game_auto_update(3, 1); // direct launch-only
        assert!(!lib.auto_queued.seen(3, &release));
        assert!(lib.compare_global_update_default(lib.global_update_default_review(), true));
        assert!(!lib.auto_queued.seen(1, &release)); // no resurrection
        let fresh = lib.auto_queued.publish(17, 10, 1, release.clone()).unwrap();
        drop((inherited, explicit, other));
        assert!(lib.auto_queued.seen(1, &release));
        let mut saved = Saved { default_auto_updates: Some(false), ..Default::default() };
        saved.games.entry(1).or_default().auto_update = 3;
        lib.restore_update_preferences(&saved, false); // new pair remains allowed
        assert!(lib.auto_queued.seen(1, &release));
        saved.games.get_mut(&1).unwrap().auto_update = 255; // unreadable cannot grant
        lib.restore_update_preferences(&saved, true);
        assert!(!lib.auto_queued.seen(1, &release));
        drop(fresh);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_download_rule_changes_do_not_clear_release_suppression_or_cancel_guard() {
        use client::download::auto_guard::{Release, blocked};
        use std::time::SystemTime;
        let mut lib = Library::default();
        let old = Release { branch: "public".into(), build_id: 41 };
        let new = Release { branch: "public".into(), build_id: 42 };
        let _offer = lib.auto_queued.publish(17, 10, 17, Some(old.clone())).unwrap();
        let rule = fixture_update_rules();
        assert!(!lib.auto_update_schedule.should_scan(Some(rule), SystemTime::UNIX_EPOCH, false));
        assert!(lib.auto_update_schedule.should_scan(Some(rule), SystemTime::UNIX_EPOCH, false));
        lib.set_game_auto_update(17, 2);
        lib.compare_global_update_default(lib.global_update_default_review(), true);
        let changed = AutoUpdateRules { inherited: false, per_game_revision: lib.auto_update_revision, ..rule };
        assert!(!lib.auto_update_schedule.should_scan(Some(changed), SystemTime::UNIX_EPOCH, false));
        assert!(lib.auto_update_schedule.should_scan(Some(changed), SystemTime::UNIX_EPOCH, false));
        assert!(lib.auto_queued.seen(17, &Some(old.clone())));
        assert!(blocked(Some(&old), Some(&old)));
        assert!(blocked(Some(&old), None));
        assert!(!blocked(Some(&old), Some(&new)));
        let mut held = client::download::held::Queue::default();
        held.catalog_ready = true;
        held.unreadable = true;
        assert!(held.skip_auto(17, Some(&new)), "preference changes never bypass the held ledger");
    }

    #[test]
    fn automatic_update_priority_keeps_libraries_and_tie_order() {
        let mut lib = Library::default();
        lib.set_game_auto_update(4, 2);
        lib.set_game_auto_update(2, 2);
        lib.set_game_auto_update(1, 0);
        let mut due = [(3, "sd".into()), (4, "main".into()), (1, "main".into()), (2, "sd".into())];
        lib.prioritize_updates(&mut due);
        assert_eq!(due, [(4, "main".into()), (2, "sd".into()), (3, "sd".into()), (1, "main".into())]);
    }

    fn m29d_copy(
        app_id: AppId,
        name: &str,
        library: &str,
        folder: &str,
        state: model::InstallState,
        size_on_disk: u64,
        last_update_bytes: Option<u64>,
    ) -> InstalledGame {
        let lib = PathBuf::from(library);
        InstalledGame {
            app_id,
            name: name.into(),
            install_dir: lib.join("steamapps").join("common").join(folder),
            library: lib,
            size_on_disk,
            last_updated: Some(1_700_000_000),
            last_update_bytes,
            last_played: None,
            playtime_minutes: None,
            state,
        }
    }

    fn m29d_app(app_id: AppId, name: &str, branches: &[(&str, u64)]) -> model::OwnedApp {
        model::OwnedApp {
            app_id,
            name: name.into(),
            branches: branches
                .iter()
                .map(|(b, build_id)| model::Branch {
                    name: (*b).into(),
                    build_id: *build_id,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn m29d_witness(mount: &str, canonical: &str) -> copy_update_plans::VolumeWitness {
        copy_update_plans::VolumeWitness {
            mount_point: PathBuf::from(mount),
            canonical_root: PathBuf::from(canonical),
        }
    }

    #[test]
    fn m29d_two_libraries_primary_current_secondary_outdated_and_auto_policy() {
        let main_lib = "/fixture/main";
        let sd1_lib = "/run/media/player/SD1/SteamLibrary";
        let sd2_lib = "/run/media/player/SD2/SteamLibrary";
        let copy_a = m29d_copy(42, "Half-Life 2", main_lib, "Half-Life 2", model::InstallState::Installed, 18_000_000_000, Some(500_000_000));
        let copy_b_req = m29d_copy(42, "Half-Life 2", sd1_lib, "Half-Life 2", model::InstallState::UpdateRequired, 18_000_000_000, Some(250_000_000));
        let copy_b_old = m29d_copy(42, "Half-Life 2", sd1_lib, "Half-Life 2", model::InstallState::Installed, 18_000_000_000, None);
        let copy_c_old = m29d_copy(42, "Half-Life 2", sd2_lib, "Half-Life 2", model::InstallState::UpdateRequired, 18_000_000_000, None);
        let app = m29d_app(42, "Half-Life 2", &[("public", 200)]);
        let libs = vec![PathBuf::from(main_lib), PathBuf::from(sd1_lib), PathBuf::from(sd2_lib)];
        let vol = |p: &std::path::Path| -> Option<copy_update_plans::VolumeWitness> {
            match p.to_str() {
                Some("/fixture/main") => Some(m29d_witness("/", "/fixture/main")),
                Some("/run/media/player/SD1/SteamLibrary") => Some(m29d_witness("/run/media/player/SD1", "/run/media/player/SD1/SteamLibrary")),
                Some("/run/media/player/SD2/SteamLibrary") => Some(m29d_witness("/run/media/player/SD2", "/run/media/player/SD2/SteamLibrary")),
                _ => None,
            }
        };

        // Case 1: Primary A is up-to-date (build 200), secondary B has UpdateRequired.
        let all = vec![copy_a.clone(), copy_b_req.clone()];
        let preferred = vec![copy_a.clone()];
        let input = copy_update_plans::CopyPlanInput {
            all_copies: &all,
            preferred_games: &preferred,
            libraries: &libs,
            incomplete_scans: &[],
            steam_root: std::path::Path::new(main_lib),
            online: true,
            strict_layout: true,
            require_volume: true,
            allow_catalog_available: true,
        };
        let planned = copy_update_plans::plan_copy_updates(
            &input,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "",
            &vol,
            |g| {
                if g.library == std::path::Path::new(main_lib) {
                    Some((200, "public".into()))
                } else {
                    Some((150, "public".into()))
                }
            },
        );
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].library, PathBuf::from(sd1_lib));
        assert!(!planned[0].preferred_copy);
        assert!(planned[0].required);
        assert!(planned[0].volume_label.contains("SD1"), "volume_label={}", planned[0].volume_label);
        assert!(planned[0].display_title.contains("Half-Life 2") && planned[0].display_title.contains("SD1"));
        assert_eq!(planned[0].delta_bytes, None);
        assert_eq!(planned[0].to_update_row().2, 0);

        // Automatic policy: primary A current, unique secondary B due -> explicit exception selects B.
        let auto_b = copy_update_plans::select_automatic_update_copy(
            &all,
            Some(&copy_a),
            &libs,
            &[],
            42,
            "",
            Some(&app),
            true,
            true,
            &vol,
            &mut |g| Some(if g.library == std::path::Path::new(main_lib) { (200, "public".into()) } else { (150, "public".into()) }),
            &|_, _| false,
        );
        assert_eq!(auto_b, copy_update_plans::AutoCopySelection::ExceptionUnique(&all[1]));

        // Case 2: Primary A current, secondary B is Installed at older build 150 (not UpdateRequired).
        let all_old = vec![copy_a.clone(), copy_b_old.clone()];
        let input_old = copy_update_plans::CopyPlanInput { all_copies: &all_old, ..input };
        let planned_old = copy_update_plans::plan_copy_updates(
            &input_old,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "",
            &vol,
            |g| Some(if g.library == std::path::Path::new(main_lib) { (200, "public".into()) } else { (150, "public".into()) }),
        );
        assert_eq!(planned_old.len(), 1);
        assert_eq!(planned_old[0].library, PathBuf::from(sd1_lib));
        assert!(!planned_old[0].required);
        assert_eq!(planned_old[0].target_build, Some(200));
        assert_eq!(planned_old[0].to_update_row().2, 0);

        // Case 3: Both A and B outdated -> preferred A ordered first, distinct volume labels, auto picks Preferred(A).
        let planned_both = copy_update_plans::plan_copy_updates(
            &input,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "",
            &vol,
            |_| Some((150, "public".into())),
        );
        assert_eq!(planned_both.len(), 2);
        assert_eq!(planned_both[0].library, PathBuf::from(main_lib));
        assert!(planned_both[0].preferred_copy);
        assert_eq!(planned_both[1].library, PathBuf::from(sd1_lib));
        assert!(!planned_both[1].preferred_copy);
        assert_ne!(planned_both[0].volume_label, planned_both[1].volume_label);
        assert_ne!(planned_both[0].display_title, planned_both[1].display_title);

        let auto_pref = copy_update_plans::select_automatic_update_copy(
            &all,
            Some(&copy_a),
            &libs,
            &[],
            42,
            "",
            Some(&app),
            true,
            true,
            &vol,
            &mut |_| Some((150, "public".into())),
            &|_, _| false,
        );
        assert_eq!(auto_pref, copy_update_plans::AutoCopySelection::Preferred(&all[0]));

        // Case 4: Primary A current, TWO non-preferred copies (B and C) due -> both listed, auto fails closed.
        let all_three = vec![copy_a.clone(), copy_b_req.clone(), copy_c_old.clone()];
        let input_three = copy_update_plans::CopyPlanInput { all_copies: &all_three, ..input };
        let planned_three = copy_update_plans::plan_copy_updates(
            &input_three,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "",
            &vol,
            |g| Some(if g.library == std::path::Path::new(main_lib) { (200, "public".into()) } else { (150, "public".into()) }),
        );
        assert_eq!(planned_three.len(), 2);
        assert_ne!(planned_three[0].volume_label, planned_three[1].volume_label);

        let auto_ambig = copy_update_plans::select_automatic_update_copy(
            &all_three,
            Some(&copy_a),
            &libs,
            &[],
            42,
            "",
            Some(&app),
            true,
            true,
            &vol,
            &mut |g| Some(if g.library == std::path::Path::new(main_lib) { (200, "public".into()) } else { (150, "public".into()) }),
            &|_, _| false,
        );
        assert_eq!(auto_ambig, copy_update_plans::AutoCopySelection::AmbiguousNonPreferred);
        assert!(auto_ambig.selected().is_none());

        // Same-mount multi-library disambiguation keeps distinct labels.
        let same_mount_labels = copy_update_plans::volume_labels_for_app(
            &[
                (std::path::Path::new("/run/media/player/SD1/LibA"), Some(std::path::Path::new("/run/media/player/SD1"))),
                (std::path::Path::new("/run/media/player/SD1/LibB"), Some(std::path::Path::new("/run/media/player/SD1"))),
            ],
            std::path::Path::new(main_lib),
        );
        assert_ne!(
            same_mount_labels[std::path::Path::new("/run/media/player/SD1/LibA")],
            same_mount_labels[std::path::Path::new("/run/media/player/SD1/LibB")],
        );
    }

    #[test]
    fn m29d_two_copies_different_branches_plan_and_auto_isolation() {
        let main_lib = "/fixture/main";
        let sd1_lib = "/run/media/player/SD1/SteamLibrary";
        let copy_a = m29d_copy(42, "Portal", main_lib, "Portal", model::InstallState::Installed, 5_000_000_000, None);
        let copy_a_req = m29d_copy(42, "Portal", main_lib, "Portal", model::InstallState::UpdateRequired, 5_000_000_000, None);
        let copy_b = m29d_copy(42, "Portal", sd1_lib, "Portal", model::InstallState::Installed, 5_000_000_000, None);
        let app = m29d_app(42, "Portal", &[("public", 200), ("beta", 305)]);
        let libs = vec![PathBuf::from(main_lib), PathBuf::from(sd1_lib)];
        let vol = |p: &std::path::Path| -> Option<copy_update_plans::VolumeWitness> {
            match p.to_str() {
                Some("/fixture/main") => Some(m29d_witness("/", "/fixture/main")),
                Some("/run/media/player/SD1/SteamLibrary") => Some(m29d_witness("/run/media/player/SD1", "/run/media/player/SD1/SteamLibrary")),
                _ => None,
            }
        };

        // No saved app branch: A is current on "public" (200), B is outdated on "beta" (300 -> 305).
        let all = vec![copy_a.clone(), copy_b.clone()];
        let preferred = vec![copy_a.clone()];
        let input = copy_update_plans::CopyPlanInput {
            all_copies: &all,
            preferred_games: &preferred,
            libraries: &libs,
            incomplete_scans: &[],
            steam_root: std::path::Path::new(main_lib),
            online: true,
            strict_layout: true,
            require_volume: true,
            allow_catalog_available: true,
        };
        let planned = copy_update_plans::plan_copy_updates(
            &input,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "",
            &vol,
            |g| Some(if g.library == std::path::Path::new(main_lib) { (200, "public".into()) } else { (300, "beta".into()) }),
        );
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].library, PathBuf::from(sd1_lib));
        assert_eq!(planned[0].installed_build, Some((300, "beta".into())));
        assert_eq!(planned[0].target_build, Some(305));

        // Saved app branch = "beta": Copy A on "public" (even UpdateRequired!) is excluded online;
        // only branch-matching Copy B is emitted and eligible for auto-update.
        let all_req_a = vec![copy_a_req.clone(), copy_b.clone()];
        let pref_req_a = vec![copy_a_req.clone()];
        let input_beta = copy_update_plans::CopyPlanInput {
            all_copies: &all_req_a,
            preferred_games: &pref_req_a,
            ..input
        };
        let planned_beta = copy_update_plans::plan_copy_updates(
            &input_beta,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "beta",
            &vol,
            |g| Some(if g.library == std::path::Path::new(main_lib) { (190, "public".into()) } else { (300, "beta".into()) }),
        );
        assert_eq!(planned_beta.len(), 1);
        assert_eq!(planned_beta[0].library, PathBuf::from(sd1_lib));

        let auto_beta = copy_update_plans::select_automatic_update_copy(
            &all_req_a,
            Some(&copy_a_req),
            &libs,
            &[],
            42,
            "beta",
            Some(&app),
            true,
            true,
            &vol,
            &mut |g| Some(if g.library == std::path::Path::new(main_lib) { (190, "public".into()) } else { (300, "beta".into()) }),
            &|_, _| false,
        );
        assert_eq!(auto_beta, copy_update_plans::AutoCopySelection::ExceptionUnique(&all_req_a[1]));

        // Saved app branch = "beta", A is current on "beta" (305), B is outdated on "public" (190):
        // generic/auto update must NOT silently switch B onto "beta".
        let planned_none = copy_update_plans::plan_copy_updates(
            &input,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "beta",
            &vol,
            |g| Some(if g.library == std::path::Path::new(main_lib) { (305, "beta".into()) } else { (190, "public".into()) }),
        );
        assert!(planned_none.is_empty());

        // Release skip on A's branch ("public"@200) does not suppress B's distinct branch ("beta"@305).
        let auto_skip_branch = copy_update_plans::select_automatic_update_copy(
            &all_req_a,
            Some(&copy_a_req),
            &libs,
            &[],
            42,
            "",
            Some(&app),
            true,
            true,
            &vol,
            &mut |g| Some(if g.library == std::path::Path::new(main_lib) { (190, "public".into()) } else { (300, "beta".into()) }),
            &|branch, build| branch == "public" && build == 200,
        );
        assert_eq!(auto_skip_branch, copy_update_plans::AutoCopySelection::ExceptionUnique(&all_req_a[1]));
    }

    #[test]
    fn m29d_lost_mount_and_incomplete_scan_exclude_copy_without_blocking_live_sibling() {
        let main_lib = "/fixture/main";
        let sd1_lib = "/run/media/player/SD1/SteamLibrary";
        let copy_a = m29d_copy(42, "Hades", main_lib, "Hades", model::InstallState::UpdateRequired, 9_000_000_000, None);
        let copy_b = m29d_copy(42, "Hades", sd1_lib, "Hades", model::InstallState::UpdateRequired, 9_000_000_000, None);
        let app = m29d_app(42, "Hades", &[("public", 200)]);
        let all = vec![copy_a.clone(), copy_b.clone()];
        let preferred = vec![copy_a.clone()];
        let main_vol = |p: &std::path::Path| -> Option<copy_update_plans::VolumeWitness> {
            (p == std::path::Path::new(main_lib)).then(|| m29d_witness("/", main_lib))
        };
        let both_vols = |p: &std::path::Path| -> Option<copy_update_plans::VolumeWitness> {
            match p.to_str() {
                Some("/fixture/main") => Some(m29d_witness("/", main_lib)),
                Some("/run/media/player/SD1/SteamLibrary") => Some(m29d_witness("/run/media/player/SD1", sd1_lib)),
                _ => None,
            }
        };

        // 1. Missing from live libraries list.
        let only_main_libs = vec![PathBuf::from(main_lib)];
        assert_eq!(
            copy_update_plans::resolve_exact_copy(&all, &only_main_libs, &[], 42, std::path::Path::new(sd1_lib), true, true, &both_vols),
            Err(CopyUpdateReject::MissingMount),
        );
        // 2. Present in incomplete_scans.
        let all_libs = vec![PathBuf::from(main_lib), PathBuf::from(sd1_lib)];
        let incomplete = vec![PathBuf::from(sd1_lib)];
        assert_eq!(
            copy_update_plans::resolve_exact_copy(&all, &all_libs, &incomplete, 42, std::path::Path::new(sd1_lib), true, true, &both_vols),
            Err(CopyUpdateReject::IncompleteScan),
        );
        // 3. Volume witness vanished (mount lost).
        assert_eq!(
            copy_update_plans::resolve_exact_copy(&all, &all_libs, &[], 42, std::path::Path::new(sd1_lib), true, true, &main_vol),
            Err(CopyUpdateReject::MissingMount),
        );

        // Both online and offline, lost-mount Copy B is excluded while live Copy A survives.
        for online in [true, false] {
            let input = copy_update_plans::CopyPlanInput {
                all_copies: &all,
                preferred_games: &preferred,
                libraries: &all_libs,
                incomplete_scans: &[],
                steam_root: std::path::Path::new(main_lib),
                online,
                strict_layout: true,
                require_volume: true,
                allow_catalog_available: online,
            };
            let planned = copy_update_plans::plan_copy_updates(
                &input,
                |_| false,
                |id| (id == 42).then_some(&app),
                |_, fallback| fallback.to_owned(),
                |_| "",
                &main_vol,
                |_| Some((150, "public".into())),
            );
            assert_eq!(planned.len(), 1);
            assert_eq!(planned[0].library, PathBuf::from(main_lib));
        }

        // If preferred Copy A lost its mount while Copy B is live and due, auto selects Copy B.
        let sd_only_vol = |p: &std::path::Path| -> Option<copy_update_plans::VolumeWitness> {
            (p == std::path::Path::new(sd1_lib)).then(|| m29d_witness("/run/media/player/SD1", sd1_lib))
        };
        let auto = copy_update_plans::select_automatic_update_copy(
            &all,
            Some(&copy_a),
            &all_libs,
            &[],
            42,
            "",
            Some(&app),
            true,
            true,
            &sd_only_vol,
            &mut |_| Some((150, "public".into())),
            &|_, _| false,
        );
        assert_eq!(auto, copy_update_plans::AutoCopySelection::ExceptionUnique(&all[1]));
    }

    #[test]
    fn m29d_duplicate_same_path_and_volume_alias_fail_closed() {
        let main_lib = "/fixture/main";
        let sd1_lib = "/run/media/player/SD1/SteamLibrary";
        let sd1_slash = "/run/media/player/SD1/SteamLibrary/";
        let sd1_alias = "/mnt/alias_sd1/SteamLibrary";
        let copy_main = m29d_copy(42, "Celeste", main_lib, "Celeste", model::InstallState::UpdateRequired, 2_000_000_000, None);
        let copy_sd = m29d_copy(42, "Celeste", sd1_lib, "Celeste", model::InstallState::UpdateRequired, 2_000_000_000, None);
        let copy_sd_slash = m29d_copy(42, "Celeste", sd1_slash, "Celeste", model::InstallState::UpdateRequired, 2_000_000_000, None);
        let copy_sd_alias = m29d_copy(42, "Celeste", sd1_alias, "Celeste", model::InstallState::UpdateRequired, 2_000_000_000, None);
        let app = m29d_app(42, "Celeste", &[("public", 200)]);
        let libs = vec![PathBuf::from(main_lib), PathBuf::from(sd1_lib), PathBuf::from(sd1_alias)];
        let vol = |p: &std::path::Path| -> Option<copy_update_plans::VolumeWitness> {
            match p.to_str() {
                Some("/fixture/main") => Some(m29d_witness("/", main_lib)),
                Some("/run/media/player/SD1/SteamLibrary")
                | Some("/run/media/player/SD1/SteamLibrary/")
                | Some("/mnt/alias_sd1/SteamLibrary") => {
                    Some(m29d_witness("/run/media/player/SD1", sd1_lib))
                }
                _ => None,
            }
        };

        // Exact & trailing-slash duplicate paths on SD1 fail closed; clean Main copy still survives.
        let dup_paths = vec![copy_main.clone(), copy_sd.clone(), copy_sd_slash.clone()];
        let pref = vec![copy_main.clone()];
        assert_eq!(
            copy_update_plans::resolve_exact_copy(&dup_paths, &libs, &[], 42, std::path::Path::new(sd1_lib), true, true, &vol),
            Err(CopyUpdateReject::DuplicateOrAmbiguousCopy),
        );
        let input = copy_update_plans::CopyPlanInput {
            all_copies: &dup_paths,
            preferred_games: &pref,
            libraries: &libs,
            incomplete_scans: &[],
            steam_root: std::path::Path::new(main_lib),
            online: true,
            strict_layout: true,
            require_volume: true,
            allow_catalog_available: true,
        };
        let planned = copy_update_plans::plan_copy_updates(
            &input,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "",
            &vol,
            |_| Some((100, "public".into())),
        );
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].library, PathBuf::from(main_lib));

        // Symlink/bind-mount alias resolving to identical (canonical_root, mount_point) fails closed for both.
        let alias_only = vec![copy_sd.clone(), copy_sd_alias.clone()];
        assert_eq!(
            copy_update_plans::resolve_exact_copy(&alias_only, &libs, &[], 42, std::path::Path::new(sd1_lib), true, true, &vol),
            Err(CopyUpdateReject::DuplicateOrAmbiguousCopy),
        );
        assert_eq!(
            copy_update_plans::resolve_exact_copy(&alias_only, &libs, &[], 42, std::path::Path::new(sd1_alias), true, true, &vol),
            Err(CopyUpdateReject::DuplicateOrAmbiguousCopy),
        );
        let auto_alias = copy_update_plans::select_automatic_update_copy(
            &alias_only,
            Some(&copy_sd),
            &libs,
            &[],
            42,
            "",
            Some(&app),
            true,
            true,
            &vol,
            &mut |_| Some((100, "public".into())),
            &|_, _| false,
        );
        assert_eq!(auto_alias, copy_update_plans::AutoCopySelection::None);

        // Cross-app install_dir collision rejects both apps.
        let other_app_same_dir = m29d_copy(99, "Other", sd1_lib, "Celeste", model::InstallState::UpdateRequired, 2_000_000_000, None);
        let cross = vec![copy_sd.clone(), other_app_same_dir];
        assert_eq!(
            copy_update_plans::resolve_exact_copy(&cross, &libs, &[], 42, std::path::Path::new(sd1_lib), true, true, &vol),
            Err(CopyUpdateReject::DuplicateOrAmbiguousCopy),
        );
    }

    #[test]
    fn m29d_unknown_delta_never_masquerades_as_size_on_disk_or_last_update_bytes() {
        let main_lib = "/fixture/main";
        let copy = m29d_copy(
            42,
            "BigGame",
            main_lib,
            "BigGame",
            model::InstallState::UpdateRequired,
            85_000_000_000,
            Some(3_200_000_000),
        );
        let app = m29d_app(42, "BigGame", &[("public", 200)]);
        let all = vec![copy.clone()];
        let libs = vec![PathBuf::from(main_lib)];
        let vol = |p: &std::path::Path| -> Option<copy_update_plans::VolumeWitness> {
            (p == std::path::Path::new(main_lib)).then(|| m29d_witness("/", main_lib))
        };
        let input = copy_update_plans::CopyPlanInput {
            all_copies: &all,
            preferred_games: &all,
            libraries: &libs,
            incomplete_scans: &[],
            steam_root: std::path::Path::new(main_lib),
            online: true,
            strict_layout: true,
            require_volume: true,
            allow_catalog_available: true,
        };
        let planned = copy_update_plans::plan_copy_updates(
            &input,
            |_| false,
            |id| (id == 42).then_some(&app),
            |_, fallback| fallback.to_owned(),
            |_| "",
            &vol,
            |_| Some((150, "public".into())),
        );
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].delta_bytes, None);
        let row = planned[0].to_update_row();
        assert_eq!(row.2, 0, "unknown delta must never substitute size_on_disk or last_update_bytes");
        assert!(row.4);

        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let mut lib = Library::default();
            let mut state = client::State::default();
            state.steam_id = 7;
            state.launch_epoch = 1;
            state.link = client::Link::Online;
            state.apps = Some(BTreeMap::from([(42, app)]));
            let mut local = local::LocalState::default();
            local.steam_root = PathBuf::from(main_lib);
            local.libraries = libs;
            local.games = all;
            let theme = Theme::default();
            let mut registry = extensions::Registry::default();
            let mut actions = Vec::new();
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let rows = lib.games_needing_update(&ctx);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].0, 42);
            assert_eq!(rows[0].2, 0, "non-ARM64 games_needing_update must never report size_on_disk as delta");
            assert!(rows[0].4);
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn m29d_update_all_and_single_copy_enforce_single_writer_and_reject_bad_copy() {
        let main_lib = "/fixture/main";
        let sd1_lib = "/fixture/sd1";
        let lost_lib = "/fixture/lost";
        let dup_lib = "/fixture/dup";
        let copy_42_a = m29d_copy(42, "Alpha", main_lib, "Alpha", model::InstallState::UpdateRequired, 10_000, None);
        let copy_42_b = m29d_copy(42, "Alpha", sd1_lib, "Alpha", model::InstallState::UpdateRequired, 10_000, None);
        let copy_77_lost = m29d_copy(77, "Lost", lost_lib, "Lost", model::InstallState::UpdateRequired, 10_000, None);
        let copy_55_dup1 = m29d_copy(55, "Dup", dup_lib, "Dup", model::InstallState::UpdateRequired, 10_000, None);
        let copy_55_dup2 = copy_55_dup1.clone();
        let copy_99 = m29d_copy(99, "Beta", main_lib, "Beta", model::InstallState::UpdateRequired, 10_000, None);

        let mut lib = Library::default();
        for id in [42, 55, 77, 99] {
            lib.games.entry(id).or_default().language = "english".into();
        }
        let mut state = client::State::default();
        state.steam_id = 7;
        state.launch_epoch = 3;
        state.link = client::Link::Online;
        state.account = "fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        let mut local = local::LocalState::default();
        local.steam_root = PathBuf::from(main_lib);
        local.libraries = vec![PathBuf::from(main_lib), PathBuf::from(sd1_lib), PathBuf::from(dup_lib)];
        local.games = vec![
            copy_42_a.clone(),
            copy_42_b.clone(),
            copy_77_lost.clone(),
            copy_55_dup1.clone(),
            copy_55_dup2,
            copy_99.clone(),
        ];

        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let batch = vec![
                (42, "Alpha · Main library".into(), 0, PathBuf::from(main_lib), true),
                (42, "Alpha · Additional library".into(), 0, PathBuf::from(sd1_lib), true),
                (77, "Lost".into(), 0, PathBuf::from(lost_lib), true),
                (55, "Dup".into(), 0, PathBuf::from(dup_lib), true),
                (99, "Beta".into(), 0, PathBuf::from(main_lib), true),
            ];
            let outcomes = lib.queue_update_all(&mut ctx, &batch);
            assert_eq!(
                outcomes,
                vec![
                    CopyUpdateOutcome::Queued { app_id: 42, library: PathBuf::from(main_lib) },
                    CopyUpdateOutcome::DeferredSameAppActive {
                        app_id: 42,
                        library: PathBuf::from(sd1_lib),
                        active_library: Some(PathBuf::from(main_lib)),
                    },
                    CopyUpdateOutcome::Rejected {
                        app_id: 77,
                        library: PathBuf::from(lost_lib),
                        reason: CopyUpdateReject::MissingMount,
                    },
                    CopyUpdateOutcome::Rejected {
                        app_id: 55,
                        library: PathBuf::from(dup_lib),
                        reason: CopyUpdateReject::DuplicateOrAmbiguousCopy,
                    },
                    CopyUpdateOutcome::Queued { app_id: 99, library: PathBuf::from(main_lib) },
                ]
            );
        }
        // Exactly two Command::Install requests emitted: never concurrent second copy for App 42,
        // never rejected copies 77/55, and rejection did not abort App 99.
        let mut sent = Vec::new();
        while let Ok(cmd) = commands.try_recv() {
            if let Command::Install(req) = cmd {
                sent.push((req.app_id, req.library));
            }
        }
        assert_eq!(sent, vec![(42, PathBuf::from(main_lib)), (99, PathBuf::from(main_lib))]);
        assert!(
            actions.iter().any(|a| matches!(a, extensions::Action::Toast(msg) if msg.contains(t!("Wait for the download to finish first.")))),
            "expected same-app multi-copy conflict feedback toast"
        );

        // DownloadFinished clears App 42's in-flight slot so sibling Copy B can now be explicitly queued.
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&client::Event::DownloadFinished { app_id: 42, result: Ok(String::new()) }, &mut ctx);
            let retry_b = lib.try_queue_update_copy(&mut ctx, 42, PathBuf::from(sd1_lib));
            assert_eq!(retry_b, CopyUpdateOutcome::Queued { app_id: 42, library: PathBuf::from(sd1_lib) });
        }
        assert!(matches!(commands.try_recv(), Ok(Command::Install(req)) if req.app_id == 42 && req.library == PathBuf::from(sd1_lib)));
        assert!(commands.try_recv().is_err());

        // When FIRST copy of App 42 is rejected (lost mount), it does not lock App 42,
        // so the SECOND valid copy in the same UpdateAll batch still queues cleanly.
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&client::Event::DownloadFinished { app_id: 42, result: Ok(String::new()) }, &mut ctx);
            let outcomes = lib.queue_update_all(
                &mut ctx,
                &[
                    (42, "Alpha · Lost".into(), 0, PathBuf::from(lost_lib), true),
                    (42, "Alpha · SD1".into(), 0, PathBuf::from(sd1_lib), true),
                ],
            );
            assert_eq!(
                outcomes,
                vec![
                    CopyUpdateOutcome::Rejected {
                        app_id: 42,
                        library: PathBuf::from(lost_lib),
                        reason: CopyUpdateReject::MissingMount,
                    },
                    CopyUpdateOutcome::Queued { app_id: 42, library: PathBuf::from(sd1_lib) },
                ]
            );
        }
        assert!(matches!(commands.try_recv(), Ok(Command::Install(req)) if req.app_id == 42 && req.library == PathBuf::from(sd1_lib)));
        assert!(commands.try_recv().is_err());

        // Active download in ctx.state blocks updating a sibling copy of the same AppID.
        state.downloads.insert(
            42,
            model::DownloadStatus {
                app_id: 42,
                phase: model::DownloadPhase::Downloading,
                install_dir: Some(copy_42_a.install_dir.clone()),
                ..Default::default()
            },
        );
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&client::Event::DownloadFinished { app_id: 42, result: Ok(String::new()) }, &mut ctx);
            let blocked = lib.try_queue_update_copy(&mut ctx, 42, PathBuf::from(sd1_lib));
            assert_eq!(
                blocked,
                CopyUpdateOutcome::DeferredSameAppActive {
                    app_id: 42,
                    library: PathBuf::from(sd1_lib),
                    active_library: Some(PathBuf::from(main_lib)),
                }
            );
        }
        assert!(commands.try_recv().is_err());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn protocol_detail_cannot_retarget_a_deferred_action() {
        let mut lib = Library::default();
        lib.on_navigate("library", Some("verify:7"));
        assert!(lib.pending.is_some());
        lib.on_navigate("library", Some("42"));
        assert_eq!(lib.selected, Some(42));
        assert!(lib.pending.is_none());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn private_wrapper_choices_round_trip_without_shortcut_or_remote_cross_talk() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut lib = Library::default();
        let chosen = PluginWrapperChoices { vela: true, ..Default::default() };
        lib.set_game_plugin_wrappers(42, chosen);
        let other = PluginWrapperChoices { lsfg_vk: true, ..Default::default() };
        lib.custom.push(CustomGame { exe: "/games/p".into(), owner_account_id: Some(1),
            steam_app_id: Some(42), plugin_wrappers: other, ..Default::default() });
        lib.custom.push(CustomGame { exe: "/games/p".into(), owner_account_id: Some(2),
            steam_app_id: Some(42), ..Default::default() });
        let args = lib.launch_args_for(42);
        assert!(args.plugin_wrappers().vela);
        assert!(args.clone().without_automatic_cloud().plugin_wrappers().vela);
        assert_eq!(args.plugin_wrappers(), args.clone().plugin_wrappers());
        assert!(serde_json::to_value(&args).unwrap().get("plugin_wrappers").is_none());
        assert!(!lib.save().unwrap().contains("plugin_wrappers")); // never duplicated in extension prefs
        assert!(WrapperFile::read(tmp.path()).unwrap().is_none());
        WrapperFile::capture(&lib).write(tmp.path()).unwrap();
        let mut restored = Library::default();
        restored.custom = lib.custom.clone();
        for g in &mut restored.custom { g.plugin_wrappers = Default::default(); }
        WrapperFile::read(tmp.path()).unwrap().unwrap().restore(&mut restored);
        assert_eq!(restored.game_plugin_wrappers(42), chosen);
        assert_eq!(restored.custom[0].plugin_wrappers, other);
        assert!(restored.custom[1].plugin_wrappers.empty());
        // Preserve unrelated old state rather than overwrite or implicitly import it.
        let file = tmp.path().join("games.json");
        std::fs::write(&file, b"{}").unwrap();
        assert!(WrapperFile::capture(&lib).write(tmp.path()).is_err());
        assert_eq!(std::fs::read(file).unwrap(), b"{}");
    }

    #[test]
    fn launch_args_for_carries_controller_override() {
        let mut lib = Library::default();
        lib.games.insert(
            620,
            GameSettings {
                args: "-novid".into(),
                controller: 2,
                ..Default::default()
            },
        );
        let args = lib.launch_args_for(620);
        assert_eq!(args.user, "-novid");
        assert_eq!(args.controller, 2);
        assert_eq!(lib.launch_args_for(440).controller, 0);
    }

    #[test]
    fn whats_new_enabled_respects_shared_flags() {
        let mut lib = Library::default();
        assert!(lib.whats_new_enabled());

        let flags = std::sync::Arc::new(std::sync::Mutex::new(super::super::settings::AppFlags {
            show_whats_new: true,
            ..Default::default()
        }));
        lib.flags = Some(flags.clone());
        assert!(lib.whats_new_enabled());

        lib.set_whats_new_enabled(false);
        assert!(!lib.whats_new_enabled());
        assert!(!flags.lock().unwrap().show_whats_new);
    }

    #[test]
    fn sidebar_groups_sort_by_collections_with_uncategorized_and_favorites() {
        let mut lib = Library::default();
        lib.favorites.insert(10);
        lib.collections = vec![
            Collection { name: "Valve".into(), games: [10, 20].into_iter().collect(), steam_id: Some("uc-valve".into()) },
            Collection { name: "Capcom".into(), games: [30].into_iter().collect(), steam_id: Some("uc-capcom".into()) },
            Collection { name: "Empty".into(), games: BTreeSet::new(), steam_id: Some("uc-empty".into()) },
        ];
        let items = vec![
            Entry { app_id: 10, name: "Portal 2", installed: None, owned: None },
            Entry { app_id: 20, name: "Half-Life 2", installed: None, owned: None },
            Entry { app_id: 30, name: "Resident Evil", installed: None, owned: None },
            Entry { app_id: 40, name: "Stray", installed: None, owned: None },
        ];
        let groups = lib.sidebar_groups_with_history(&items, None, themes::LibraryGrouping::Installed, "Not installed", true);
        let summary: Vec<(&str, Vec<AppId>)> = groups.iter().map(|g| (g.label.as_str(), g.games.iter().map(|e| e.app_id).collect())).collect();
        assert_eq!(summary, vec![
            ("Favorites", vec![10]),
            ("Capcom", vec![30]),
            ("Empty", vec![]),
            ("Valve", vec![10, 20]),
            ("Uncategorized", vec![40]),
        ]);
        // Search/filtering hides empty collections.
        lib.search = "portal".into();
        let filtered_items = vec![Entry { app_id: 10, name: "Portal 2", installed: None, owned: None }];
        let filtered_groups = lib.sidebar_groups_with_history(&filtered_items, None, themes::LibraryGrouping::Installed, "Not installed", true);
        let labels: Vec<&str> = filtered_groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, vec!["Favorites", "Valve"]);

        // Hiding collections falls back to Installed / Not installed.
        lib.search.clear();
        let fallback = lib.sidebar_groups_with_history(&items, None, themes::LibraryGrouping::Installed, "Not installed", false);
        let fallback_labels: Vec<&str> = fallback.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(fallback_labels, vec!["Favorites", "Not installed"]);
    }

    #[test]
    fn sidebar_collection_dropdown_toggles_persists_and_cleans_up_on_delete() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let mut lib = Library::default();
        lib.collections = vec![
            Collection { name: "Capcom".into(), games: [1].into_iter().collect(), steam_id: Some("uc-1".into()) },
            Collection { name: "Valve".into(), games: [2].into_iter().collect(), steam_id: Some("uc-2".into()) },
        ];
        let key = collection_key(&lib.collections[0]);
        let header_center = std::cell::Cell::new(egui::Pos2::ZERO);
        let render = |events: Vec<egui::Event>, lib: &mut Library| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 200.0))), events, ..Default::default() }, |ui| {
                let open = lib.is_group_open(ui, &key, false);
                let resp = sidebar_group_header(ui, &theme, "Capcom", 1, open, 240.0);
                header_center.set(resp.rect.center());
                if resp.clicked() {
                    lib.toggle_group(ui, &key, false);
                }
            });
            out.textures_delta.clear();
        };
        let click = |pos| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
        ];
        render(vec![], &mut lib);
        assert!(!lib.collapsed_groups.contains(&key));
        render(click(header_center.get()), &mut lib);
        assert!(lib.collapsed_groups.contains(&key));

        // Collapse state survives save/load.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { lib.collection_owner = Some(7); }
        let saved = lib.save().expect("save");
        let mut restored = Library::default();
        restored.load(&saved);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        restored.switch_collections(Some(7));
        assert!(restored.collapsed_groups.contains(&key));

        // Deleting a collection removes its collapse entry and keeps Filter::Collection aligned.
        restored.filter = Filter::Collection(1);
        restored.delete_collection(0);
        assert!(!restored.collapsed_groups.contains(&key));
        assert!(restored.filter == Filter::Collection(0));
    }
}

/// What installing a game needs (for Big Picture's install screen).
#[derive(Clone)]
pub(crate) struct InstallPlan {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub picker: install_storage::Picker,
    /// Library folders with their free space.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    pub libraries: Vec<(std::path::PathBuf, u64)>,
    /// Empty until an explicit choice on Odin. Else the one with the most free space.
    pub default: std::path::PathBuf,
    /// Size on disk.
    pub size: u64,
    pub choose_platform: bool,
}

impl Library {
    pub(crate) fn current_install_estimate(&self, ctx: &Ctx, id: AppId, platform: &str) -> CurrentInstallEstimate {
        let settings=self.games.get(&id).cloned().unwrap_or_default();
        scoped_new_install_estimate(ctx,self.account,id,platform,&settings)
    }

    pub(crate) fn install_plan(&self, ctx: &Ctx, id: AppId, platform: &str) -> InstallPlan {
        let mut d = InstallDialog::new(id, ctx);
        d.platform = platform.into();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let libraries = d.libraries.iter().map(|l| (l.clone(), fs4_free(l).unwrap_or(0))).collect();
        let size = self.current_install_estimate(ctx,id,platform).bytes().total.unwrap_or(0);
        InstallPlan {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            picker: d.picker,
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            libraries,
            default: d.library, size, choose_platform: d.choose_platform
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn install_selected(&mut self, ctx: &mut Ctx, id: AppId, path: PathBuf, shortcut: bool, platform: &str, picker: &install_storage::Picker, estimate: &CurrentInstallEstimate) -> bool {
        if !self.queue_install_as(ctx, id, Some(path.clone()), platform.into(), Some(picker), false, Some(estimate)) {
            return false;
        }
        if shortcut {
            self.shortcut_after_install.insert(id, path);
        } else {
            self.shortcut_after_install.remove(&id);
        }
        true
    }

    /// Install to a chosen folder, with a desktop shortcut afterwards if asked.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn install_to(&mut self, ctx: &mut Ctx, id: AppId, library: std::path::PathBuf, shortcut: bool, platform: &str) {
        if shortcut {
            self.shortcut_after_install.insert(id, library.clone());
        }
        self.queue_install_as(ctx, id, Some(library), platform.into());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn checked_copy(&self, game: &InstalledGame) -> bool {
        self.reports.get(&game.app_id).is_some_and(|report| report.applies_to(game))
    }

    /// Read the same saved per-game policy as the automatic queue. Do not
    /// export a stale account's preferences or imply a per-copy start time.
    pub(crate) fn download_update_mode(&self, owner: model::SteamId, id: AppId) -> Option<u8> {
        (owner != 0 && self.account == Some(owner))
            .then(|| self.games.get(&id).map_or(0, |g| g.auto_update))
            .filter(|mode| *mode <= 3)
    }

    /// next_update_check arms a *library scan*, never a particular job. The
    /// actual owner-bound deadline is useful, but must stay in the header.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn download_scan_wait(
        &self, state: &client::State, now: std::time::SystemTime,
    ) -> Option<std::time::Duration> {
        let flags = self.flags.as_ref().and_then(|f| f.lock().ok().map(|f| *f))?;
        self.auto_update_schedule.wait(self.auto_update_rules(state, flags), now)
    }

    /// Per-game settings & state snapshot for Big Picture's Manage page.
    pub(crate) fn game_manage_snapshot(&self, id: AppId) -> GameManageSnapshot {
        let s = self.games.get(&id);
        let verify_report = self.reports.get(&id).map(|r| (r.ok, r.files, r.healthy()));
        GameManageSnapshot {
            favorite: self.favorites.contains(&id),
            hidden: self.hidden.contains(&id),
            cloud_off: s.is_some_and(|g| g.cloud_off),
            overlay_on: s.map_or(true, |g| g.overlay_on),
            auto_update: s.map_or(0, |g| g.auto_update),
            background: s.map_or(0, |g| g.background),
            branch: s.map(|g| g.branch.clone()).unwrap_or_default(),
            language: s.map(|g| g.language.clone()).unwrap_or_default(),
            disabled_dlc: s.map(|g| g.disabled_dlc.clone()).unwrap_or_default(),
            enabled_dlc: s.map(|g| g.enabled_dlc.clone()).unwrap_or_default(),
            dlc_pending:self.pending_dlc.values().any(|frozen|frozen.draft.scope.app==id),
            uninstalling: self.uninstalling.contains_key(&id),
            verify_report,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            qa_verify_seq: None,
        }
    }

    fn bump_collections_rev(&mut self) {
        self.collections_rev = self.collections_rev.wrapping_add(1);
        self.bp_collection_snapshot = None;
    }

    fn sync_download_sets(&mut self, state: &client::State) {
        let active_count = state
            .downloads
            .values()
            .filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
            .count();
        if self.downloading.len() != active_count
            || !state
                .downloads
                .values()
                .filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
                .all(|d| self.downloading.get(&d.app_id) == Some(&d.paused))
        {
            self.downloading.clear();
            for d in state.downloads.values() {
                if !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed) {
                    self.downloading.insert(d.app_id, d.paused);
                }
            }
        }
        if self.queued.len() != state.download_queue.len()
            || !state.download_queue.iter().all(|id| self.queued.contains(id))
        {
            self.queued.clear();
            self.queued.extend(state.download_queue.iter().copied());
        }
    }

    pub(crate) fn collections_rev(&self) -> u64 {
        self.collections_rev
    }

    #[cfg(test)]
    pub(crate) fn favorites(&self) -> &BTreeSet<AppId> {
        &self.favorites
    }

    #[cfg(test)]
    pub(crate) fn hidden(&self) -> &BTreeSet<AppId> {
        &self.hidden
    }

    pub(crate) fn is_favorite(&self, id: AppId) -> bool {
        self.favorites.contains(&id)
    }

    pub(crate) fn toggle_favorite(&mut self, ctx: &mut Ctx, id: AppId) -> bool {
        let added = if self.favorites.remove(&id) {
            false
        } else {
            self.favorites.insert(id);
            true
        };
        self.bump_collections_rev();
        self.sync_collections(ctx);
        added
    }

    pub(crate) fn game_is_private(&self, id: AppId) -> bool {
        self.games.get(&id).is_some_and(|settings| settings.private)
    }

    /// Local Aurora privacy, not an edit to Steam account privacy.
    pub(crate) fn toggle_game_private(&mut self, id: AppId) {
        if id != 0 {
            let settings = self.games.entry(id).or_default();
            settings.private = !settings.private;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                self.private_games_rev = self.private_games_rev.wrapping_add(1);
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn private_games_rev(&self) -> u64 {
        self.private_games_rev
    }

    /// A stale Game Mode page must never display or edit the next user's library.
    pub(crate) fn managed_hidden(&self, owner: u64, current: u64) -> Option<&BTreeSet<AppId>> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let cache_owner = if self.collection_demo { None } else { self.collection_owner };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let cache_owner = self.collections_base.as_ref().map(|(id, _)| *id);
        managed_hidden_policy::same_owner(owner, current, self.account, cache_owner).then_some(&self.hidden)
    }

    /// Current account library property, not the local anonymous snapshot or
    /// a device collection. Require a loaded current cloud baseline before
    /// presenting an actionable boolean; unavailable does not mean unchecked.
    pub(crate) fn property_hidden_review(&self, state: &client::State, owner: SteamId,
        id: AppId) -> Option<PropertyHiddenReview>
    {
        if !state.online() || state.phase != client::state::Phase::LoggedIn
            || state.account == "demo" || state.launch_epoch == 0 || id == 0
            || !self.collections_loaded
            || self.collections_base.as_ref().map(|b| b.0) != Some(owner)
            || state.apps.as_ref().and_then(|apps| apps.get(&id))
                .is_none_or(|app| app.app_id != id || app.is_dlc())
        { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.active_collection_account(state)
            || matches!(self.collections_view, Some(CollectionsView::Device(_))) { return None; }
        let hidden = self.managed_hidden(owner, state.steam_id)?.contains(&id);
        let writable = !self.collections_saving
            && self.collections_retry.is_none_or(|at| std::time::Instant::now() >= at);
        Some(PropertyHiddenReview { owner, login: state.launch_epoch, app: id,
            revision: self.collections_rev, hidden, writable })
    }

    /// Recheck the entire review and read back the actual local managed
    /// membership before invalidating caches. Existing async cloud sync
    /// retains its own guards and receipt; this does not claim a remote ack.
    pub(crate) fn set_property_hidden(&mut self, ctx: &mut Ctx,
        expected: PropertyHiddenReview, desired: bool) -> bool
    {
        let allowed = expected.writable
            && self.property_hidden_review(ctx.state, expected.owner, expected.app) == Some(expected);
        if !managed_hidden_policy::compare_set(allowed, &mut self.hidden, expected.app,
            expected.hidden, desired) { return false; }
        if self.managed_hidden(expected.owner,ctx.state.steam_id)
            .map(|items| items.contains(&expected.app)) != Some(desired) { return false; }
        self.bump_collections_rev();
        self.sync_collections(ctx);
        true
    }

    pub(crate) fn restore_managed_hidden(&mut self, ctx: &mut Ctx, owner: u64, id: AppId) -> bool {
        let allowed = ctx.state.account != "demo" && self.managed_hidden(owner, ctx.state.steam_id).is_some();
        // Removal, not toggle: repeating the same row cannot hide the game again.
        if !managed_hidden_policy::remove(allowed, &mut self.hidden, id) {
            return false;
        }
        self.bump_collections_rev();
        self.sync_collections(ctx);
        true
    }

    pub(crate) fn toggle_hidden(&mut self, ctx: &mut Ctx, id: AppId) -> bool {
        let added = if self.hidden.remove(&id) {
            false
        } else {
            self.hidden.insert(id);
            true
        };
        self.bump_collections_rev();
        self.sync_collections(ctx);
        added
    }

    pub(crate) fn favorites_set(&self) -> BTreeSet<AppId> {
        self.favorites.clone()
    }

    pub(crate) fn hidden_set(&self) -> BTreeSet<AppId> {
        self.hidden.clone()
    }

    fn bp_collection_snapshot_stamp(
        &self,
        state: &client::State,
        demo: bool,
        visible: bool,
    ) -> BpCollectionSnapshotStamp {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let account_dynamic = self.account_dynamic_collections(state);
        BpCollectionSnapshotStamp {
            collection_rev: self.collections_rev,
            visible,
            demo,
            owner: state.steam_id,
            login: state.launch_epoch,
            online: state.online(),
            logged_in: state.phase == client::state::Phase::LoggedIn,
            state_demo: state.account == "demo",
            account: self.account,
            hide_collections: self.hide_collections,
            collections_loaded: self.collections_loaded,
            base_owner: self.collections_base.as_ref().map(|(who, _)| *who),
            favorites_len: self.favorites.len(),
            hidden_len: self.hidden.len(),
            collections_len: self.collections.len(),
            base_len: self.collections_base.as_ref().map_or(0, |(_, base)| base.len()),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            collection_owner: self.collection_owner,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            collection_demo: self.collection_demo,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            device_groups_view: self.device_groups(state).map(|arc| (Arc::as_ptr(&arc) as usize, arc.len())),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            account_dynamic_ptr: account_dynamic.as_ptr() as usize,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            account_dynamic_len: account_dynamic.len(),
        }
    }

    /// Shareable, immutable Big Picture snapshot of Favorites, Hidden, account
    /// collections and (on ARM64) dynamic collection sources. Hot scroll frames
    /// return the existing `Arc` in O(1) without cloning sets/members or sorting.
    pub(crate) fn bp_collection_snapshot(
        &mut self,
        state: &client::State,
        demo: bool,
        visible: bool,
    ) -> Arc<BpCollectionSnapshot> {
        let stamp = self.bp_collection_snapshot_stamp(state, demo, visible);
        if let Some((cached, snapshot)) = &self.bp_collection_snapshot
            && *cached == stamp
        {
            return Arc::clone(snapshot);
        }
        #[cfg(test)]
        {
            self.bp_collection_snapshot_builds += 1;
        }
        let collections = if visible { self.bp_account_collection_rows(state) } else { Vec::new() };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let dynamic = if !demo && state.steam_id != 0 {
            self.bp_dynamic_collection_sources(state)
        } else {
            Vec::new()
        };
        let snapshot = Arc::new(BpCollectionSnapshot {
            generation: NEXT_BP_COLLECTION_SNAPSHOT_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            collection_rev: self.collections_rev,
            favorites: Arc::new(self.favorites.clone()),
            hidden: Arc::new(self.hidden.clone()),
            collections: Arc::new(collections),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            dynamic: Arc::new(dynamic),
        });
        let stamp = self.bp_collection_snapshot_stamp(state, demo, visible);
        self.bp_collection_snapshot = Some((stamp, Arc::clone(&snapshot)));
        snapshot
    }

    pub(crate) fn empty_bp_collection_snapshot() -> Arc<BpCollectionSnapshot> {
        static EMPTY: std::sync::OnceLock<Arc<BpCollectionSnapshot>> = std::sync::OnceLock::new();
        Arc::clone(EMPTY.get_or_init(|| Arc::new(BpCollectionSnapshot {
            generation: 0,
            collection_rev: 0,
            favorites: Arc::new(BTreeSet::new()),
            hidden: Arc::new(BTreeSet::new()),
            collections: Arc::new(Vec::new()),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            dynamic: Arc::new(Vec::new()),
        })))
    }

    #[cfg(test)]
    pub(crate) fn bp_collection_snapshot_builds(&self) -> usize {
        self.bp_collection_snapshot_builds
    }

    /// Steam IDs identify signed-in static collection snapshots, for display only.
    fn bp_collection_base(&self, state: &client::State) -> Option<&client::collections::Collections> {
        if self.hide_collections || !self.collections_loaded || !state.online()
            || state.phase != client::state::Phase::LoggedIn || state.account == "demo"
            || state.steam_id == 0 || self.account != Some(state.steam_id) { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.active_collection_account(state) { return None; }
        self.collections_base.as_ref().filter(|(who, _)| *who == state.steam_id).map(|(_, base)| base)
    }

    pub(crate) fn bp_steam_static_rows(&self, state: &client::State, app: AppId) -> Vec<(String, String, bool)> {
        let Some(base) = self.bp_collection_base(state) else { return vec![]; };
        // Show the confirmed account snapshot, not a held local membership or name.
        let mut rows: Vec<_> = base.iter().filter(|(key, _)| key.starts_with("uc-"))
            .map(|(key, entry)| (key.clone(), entry.name.clone(), entry.games.contains(&app)))
            .collect();
        rows.sort_by_cached_key(|(key, name, _)| (name.to_lowercase(), key.clone()));
        rows
    }

    /// Confirmed remote rows and separately scoped, held local rows. The boolean denotes
    /// provenance only: neither kind is writable here. Never show a dirty mirror as a cloud acknowledgement.
    pub(crate) fn bp_account_collection_rows(&mut self, state: &client::State) -> Vec<(String, String, BTreeSet<AppId>, bool)> {
        let Some(base) = self.bp_collection_base(state) else { return Vec::new(); };
        let mut rows: Vec<_> = base.iter().filter(|(id, _)| id.starts_with("uc-"))
            .map(|(id, entry)| (id.clone(), entry.name.clone(), entry.games.clone(), true)).collect();
        rows.sort_by_cached_key(|(id, name, _, _)| (name.to_lowercase(), id.clone()));
        let confirmed: HashSet<_> = rows.iter().map(|(id, _, _, _)| id.clone()).collect();
        for row in self.collections.iter_mut().filter(|row| !row.name.starts_with('\0')) {
            if row.steam_id.as_deref().is_some_and(|id| id.trim().is_empty()) { row.steam_id = None; }
            let id = row.steam_id.get_or_insert_with(client::collections::new_id);
            if !confirmed.contains(id.as_str()) {
                rows.push((id.clone(), row.name.clone(), row.games.clone(), false));
            }
        }
        rows
    }

    pub(crate) fn collections_summary(&self) -> Vec<(String, BTreeSet<AppId>)> {
        if self.hide_collections {
            return Vec::new();
        }
        self.collections
            .iter()
            .filter(|c| !c.games.is_empty())
            .map(|c| (c.name.clone(), c.games.clone()))
            .collect()
    }

    pub(crate) fn set_game_cloud(&mut self, ctx: &Ctx, id: AppId, enabled: bool) {
        self.games.entry(id).or_default().cloud_off = !enabled;
        self.send_cloud_settings(ctx);
    }

    fn sync_overlay_overrides(&self) {
        let disabled: BTreeSet<AppId> = self
            .games
            .iter()
            .filter(|(_, s)| !s.overlay_on)
            .map(|(id, _)| *id)
            .collect();
        client::set_overlay_disabled_apps(disabled);
    }

    pub(crate) fn set_game_overlay(&mut self, id: AppId, enabled: bool) {
        self.games.entry(id).or_default().overlay_on = enabled;
        client::set_app_overlay(id, enabled);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn game_plugin_wrappers(&self, id: AppId) -> PluginWrapperChoices {
        self.games.get(&id).map(|x| x.plugin_wrappers).unwrap_or_default()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn set_game_plugin_wrappers(&mut self, id: AppId, wrappers: PluginWrapperChoices) {
        if self.game_plugin_wrappers(id) != wrappers {
            self.games.entry(id).or_default().plugin_wrappers = wrappers;
            self.wrappers_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(crate) fn game_launch_options(&self, id: AppId) -> &str {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // Legacy native fixture setup is never a production authority.
            #[cfg(test)]
            if self.account.is_none() && self.launch_options_book.is_none() {
                return self.games.get(&id).map_or("", |g| g.args.as_str());
            }
            if self.collection_demo { return ""; }
            return self.account.filter(|owner| *owner != 0)
                .and_then(|owner| self.launch_options_book.as_ref().map(|book| book.text(owner, id)))
                .unwrap_or("");
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        self.games.get(&id).map_or("", |game| game.args.as_str())
    }

    /// Read the authorized cached value without cloning a draft or touching disk.
    /// An unbound owner or unavailable native book is not a confirmed empty value.
    pub(crate) fn game_launch_options_for(&self, owner: SteamId, id: AppId) -> Option<&str> {
        if owner == 0 || id == 0 || self.account != Some(owner) { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if self.collection_demo { return None; }
            Some(self.launch_options_book.as_ref()?.text(owner, id))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            // The compatibility store is app-only. Never claim its nonempty
            // unowned or ambiguously edited value belongs to the current owner.
            let raw = self.game_launch_options(id);
            if raw.is_empty() { return Some(raw); }
            let own = self.launch_options_revisions.get(&(owner, id)).is_some_and(|&rev| rev != 0);
            let other = self.launch_options_revisions.keys()
                .any(|&(account, app)| app == id && account != owner);
            (own && !other).then_some(raw)
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture_set_launch_options(&mut self, owner: SteamId, id: AppId, next: &str) -> bool {
        if owner == 0 || id == 0 || self.account != Some(owner) { return false; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if self.collection_demo { return false; }
            // Isolated synthetic cache only, using the real owner/app revision compare.
            // No private-file read/write and no production persistence receipt.
            let book = self.launch_options_book.clone().unwrap_or_default();
            let expected = book.snapshot(owner, id);
            let Some(candidate) = book.compared(owner, id, &expected, next) else { return false; };
            self.launch_options_book = Some(candidate);
            true
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let Some(expected) = self.launch_options_snapshot(owner, id) else { return false; };
            self.try_save_launch_options(owner, id, &expected, next).is_ok()
        }
    }

    pub(crate) fn launch_options_snapshot(&self, owner: SteamId, id: AppId) -> Option<LaunchOptionsSnapshot> {
        if owner == 0 || id == 0 || self.account != Some(owner) { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if self.collection_demo { return None; }
            Some(self.launch_options_book.as_ref()?.snapshot(owner, id))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Some(LaunchOptionsSnapshot { owner, app: id,
            text: self.game_launch_options(id).to_owned(),
            revision: self.launch_options_revisions.get(&(owner, id)).copied().unwrap_or(0) })
    }

    pub(crate) fn try_save_launch_options(&mut self, owner: SteamId, id: AppId,
        expected: &LaunchOptionsSnapshot, next: &str) -> Result<(), String> {
        let failed = || t!("Launch options could not be saved; try again.").to_owned();
        if self.launch_options_snapshot(owner, id).as_ref() != Some(expected) {
            return Err(failed());
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let dir = client::store::config_dir();
            match LaunchOptionsBook::store_compared(&dir, owner, id, expected, next) {
                Ok(actual) => { self.launch_options_book = Some(actual); Ok(()) }
                Err(_) => {
                    // Keep the caller's draft and original token. A changed
                    // disk revision must never silently rebase it.
                    self.launch_options_book = LaunchOptionsBook::read(&dir).ok();
                    Err(failed())
                }
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            if expected.text != next {
                let rev = expected.revision.checked_add(1).ok_or_else(failed)?;
                self.games.entry(id).or_default().args = next.to_owned();
                self.launch_options_revisions.insert((owner, id), rev);
            }
            Ok(())
        }
    }

    // Existing desktop compatibility and synthetic fixture setter. Native
    // production callers must use the explicit frozen-token transaction.
    pub(crate) fn set_game_launch_options(&mut self, id: AppId, args: String) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
        {
            if let Some(owner) = self.account
                && let Some(expected) = self.launch_options_snapshot(owner, id) {
                let _ = self.try_save_launch_options(owner, id, &expected, &args);
            }
        }
        #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
        {
            self.games.entry(id).or_default().args = args;
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if let Some(owner) = self.account {
                let rev = self.launch_options_revisions.entry((owner,id)).or_default();
                *rev = rev.saturating_add(1);
            }
        }
    }

    pub(crate) fn set_game_auto_update(&mut self, id: AppId, mode: u8) {
        if id != 0 && mode <= 3 && self.games.get(&id).map_or(0, |s| s.auto_update) != mode {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !Self::automatic_update_intent(mode, self.default_auto_updates) {
                self.auto_queued.revoke(id);
            }
            self.games.entry(id).or_default().auto_update = mode;
            self.auto_update_revision = self.auto_update_revision.wrapping_add(1);
        }
    }

    /// A raw stored policy observed for the current account/app. Unknown
    /// discriminants are returned as raw data, not mapped to a known choice.
    pub(crate) fn game_auto_update_review(&self, state: &client::State,
        owner: SteamId, id: AppId) -> Option<u8>
    {
        if owner == 0 || owner != state.steam_id || self.account != Some(owner)
            || state.account == "demo" || state.launch_epoch == 0 || id == 0
            || state.apps.as_ref().and_then(|apps| apps.get(&id))
                .is_none_or(|app| app.app_id != id || app.is_dlc())
        {return None;}
        Some(self.games.get(&id).map_or(0,|s|s.auto_update))
    }

    /// Compare the actual displayed stored value and current owner. Even an
    /// unrecognized old value can be explicitly corrected, but is not treated
    /// as a confirmed inherited or high-priority value.
    pub(crate) fn compare_game_auto_update(&mut self, state: &client::State,
        owner: SteamId, id: AppId, expected: u8, desired: u8) -> bool
    {
        if desired > 3 || self.game_auto_update_review(state,owner,id)!=Some(expected) {
            return false;
        }
        if expected != desired { self.set_game_auto_update(id, desired); }
        self.download_update_mode(owner, id) == Some(desired)
    }

    fn sync_background_download_overrides(&self) {
        use client::download::{GameplayThrottleOverride, gameplay_throttle_override_from_mode};
        let map = self.games.iter().filter_map(|(&id, settings)| {
            let ov = gameplay_throttle_override_from_mode(settings.background);
            (ov != GameplayThrottleOverride::UseGlobal).then_some((id, ov))
        }).collect();
        client::download::sync_per_game_gameplay_throttles(map);
    }

    pub(crate) fn set_game_background_downloads(&mut self, id: AppId, mode: u8) {
        let mode = if mode <= 2 { mode } else { 0 };
        self.games.entry(id).or_default().background = mode;
        client::download::set_per_game_gameplay_throttle(id, client::download::gameplay_throttle_override_from_mode(mode));
    }

    fn project_game_language(&mut self, id: AppId, chosen: String) {
        let previous = self.games.get(&id).map(|settings| settings.language.clone()).unwrap_or_default();
        self.language_legacy.entry(id).or_insert(previous);
        self.set_game_language(id, &chosen);
    }

    fn replace_game_language_projection(&mut self, values: BTreeMap<AppId, String>) {
        for (id, legacy) in std::mem::take(&mut self.language_legacy) {
            if let Some(settings) = self.games.get_mut(&id) {
                settings.language = legacy;
            }
        }
        for (id, chosen) in values {
            self.project_game_language(id, chosen);
        }
    }

    #[cfg(not(test))]
    fn restore_saved_game_languages(&mut self, owner: Option<SteamId>) {
        let values = owner.and_then(|owner| match client::store::game_language_preferences(owner) {
            Ok(choices) => Some(choices),
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "Game language preferences unavailable");
                None
            }
        }).unwrap_or_default();
        self.replace_game_language_projection(values);
    }

    /// Commit to Aurora's private language store before the existing download
    /// consumers or the properties UI can see a new value. The caller still
    /// owns the presented input scope and must not auto-request any content.
    pub(crate) fn commit_game_language(
        &mut self, state: &client::State, owner: SteamId, login: u64, id: AppId,
        expected: &str, chosen: &str,
    ) -> std::io::Result<Option<String>> {
        use std::io::ErrorKind;
        if self.account != Some(owner) || client::family::viewer(state) != Some(owner)
            || login == 0 || state.launch_epoch != login || id == 0
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        // A reconnecting/cached catalogue may still expose the last row but
        // is not current authorization to write (including clearing a value).
        if !state.has_current_catalog_license(id) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let app = state.apps.as_ref().and_then(|apps| apps.get(&id))
            .filter(|app| app.app_id == id && !app.is_dlc()).ok_or(ErrorKind::NotFound)?;
        if !chosen.is_empty() && !client::game_language::choices(app).iter().any(|lang| lang == chosen) {
            return Err(ErrorKind::InvalidInput.into());
        }
        if self.games.get(&id).map_or("", |settings| settings.language.as_str()) != expected {
            return Err(ErrorKind::WouldBlock.into());
        }
        let durable = client::store::save_game_language_preference(owner, id, expected, chosen)?;
        let Some(durable) = durable.filter(|actual| actual == chosen) else { return Ok(None) };
        self.project_game_language(id, durable);
        Ok(self.games.get(&id).map(|settings| settings.language.clone()))
    }

    /// Publish a verified choice (also used by existing in-memory test fixtures).
    /// Installing content is a separate action.
    pub(crate) fn set_game_language(&mut self, id: AppId, language: &str) {
        if language.is_empty() || client::game_language::platform_key(language) {
            self.games.entry(id).or_default().language = language.to_owned();
        }
    }

    pub(crate) fn set_game_branch(&mut self, id: AppId, branch: String) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.games.get(&id).map_or("", |s| s.branch.as_str()) != branch {
            // Before a new channel is visible, retire any old uncommitted offer;
            // a delayed timer may not pin even if that old build still exists.
            self.auto_queued.revoke(id);
        }
        self.games.entry(id).or_default().branch = branch;
    }

    pub(crate) fn freeze_dlc_review(&self,ctx:&Ctx,draft:&DlcDraft,g:&InstalledGame)
        ->Result<FrozenDlcReview,DlcReviewError> {
        use DlcReviewError::Unavailable;
        let id=draft.scope.app;
        if id==0||draft.scope.owner!=ctx.state.steam_id||draft.scope.epoch!=ctx.state.launch_epoch
            || !ctx.state.online()||!draft.scope.matches_game(g)
            || !draft.current_preferences(&self.game_manage_snapshot(id))
            ||self.is_app_busy(ctx,id)||ctx.state.playing==Some(id)||ctx.state.launching==Some(id)
            ||self.pending_dlc.values().any(|frozen|frozen.draft.scope.app==id) {return Err(Unavailable);}
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let copies=if ctx.local.installations.iter().any(|x|x.app_id==id){&ctx.local.installations}else{&ctx.local.games};
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let copies=&ctx.local.games;
        let mut matching=copies.iter().filter(|x|x.app_id==id&&x.library==g.library);
        if !matching.next().is_some_and(|x|draft.scope.matches_game(x))||matching.next().is_some(){return Err(Unavailable);}
        let apps=ctx.state.apps.as_ref().ok_or(Unavailable)?;
        let app=apps.get(&id).ok_or(Unavailable)?;
        if app.is_dlc()||app.app_id!=id{return Err(Unavailable);}
        let (language,branch)=game_download_preferences(&draft.language,&draft.branch,Some(g),Some(app));
        let installed_build=local::manage::installed_build(g);
        let installed_language=client::ipc::manifest_info(id,&g.install_dir).0;
        let mut installed_depots:Vec<_>=local::manage::installed_depots(g).into_iter().map(|d|(d.depot,d.manifest,d.size,d.dlc_app)).collect();
        installed_depots.sort_unstable();
        if installed_build.0==0||installed_depots.is_empty()||installed_depots.iter().any(|d|d.0==0||d.1==0)
            ||installed_depots.windows(2).any(|p|p[0].0==p[1].0){return Err(Unavailable);}
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let target=client::download::odin::Target::update(g).map_err(|_|Unavailable)?;
        let steam_root=if ctx.local.steam_root.as_os_str().is_empty(){g.library.clone()}else{ctx.local.steam_root.clone()};
        let mut request=client::download::InstallRequest{
            app_id:id,library:g.library.clone(),steam_root,branch,language,
            skip_dlc:draft.disabled.iter().copied().collect(),add_dlc:draft.enabled.iter().copied().collect(),platform:String::new(),
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            target:Some(target),
        };
        let (target_depots,release,choices)=resolve_dlc_catalog(ctx.state,draft,&mut request,&installed_depots)?;
        // Re-read the actual baseline after planning rather than mix two file generations.
        let mut rechecked:Vec<_>=local::manage::installed_depots(g).into_iter().map(|d|(d.depot,d.manifest,d.size,d.dlc_app)).collect();
        rechecked.sort_unstable();
        if rechecked!=installed_depots||local::manage::installed_build(g)!=installed_build
            ||client::ipc::manifest_info(id,&g.install_dir).0!=installed_language{return Err(Unavailable);}
        Ok(FrozenDlcReview{draft:draft.clone(),request,installed_build,installed_language,
            installed_depots,target_depots,release,choices})
    }

    fn save_verified_dlc_preferences(&mut self,frozen:&FrozenDlcReview)->bool {
        let id=frozen.draft.scope.app;
        let Some((enabled,disabled))=frozen.verified_preferences(&self.game_manage_snapshot(id)) else {return false;};
        let saved=self.games.entry(id).or_default();
        saved.enabled_dlc=enabled;
        saved.disabled_dlc=disabled;
        true
    }

    pub(crate) fn submit_frozen_dlc(&mut self,ctx:&mut Ctx,client:&client::Client,
        frozen:&FrozenDlcReview,g:&InstalledGame)->bool {
        let current=match self.freeze_dlc_review(ctx,&frozen.draft,g) {
            Ok(current)=>current,
            Err(DlcReviewError::Ineligible(id))=>{
                ctx.toast(format!("{} {}: {}",t!("DLC"),id,t!("The reviewed content is unavailable. Return to the game and try again.")));
                return false;
            }
            Err(DlcReviewError::Unavailable)=>{
                ctx.toast(t!("The game or its installation has changed. Return to the game and try again."));return false;
            }
        };
        if !frozen.same_as(&current) {
            ctx.toast(t!("The game or its installation has changed. Return to the game and try again."));return false;
        }
        if !frozen.has_choices() { return false; }
        if !frozen.has_file_changes() {
            // Already-installed, shared, and entitlement-only changes need no
            // download request. Save only the revalidated preference delta.
            if self.save_verified_dlc_preferences(frozen) {
                ctx.toast(t!("Saved"));
                return true;
            }
            ctx.toast(t!("The game or its installation has changed. Return to the game and try again."));
            return false;
        }
        static TICKETS:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
        let Ok(ticket)=TICKETS.fetch_update(std::sync::atomic::Ordering::AcqRel,std::sync::atomic::Ordering::Acquire,|n|n.checked_add(1)) else {return false;};
        let scope=&frozen.draft.scope;
        let plan=client::download::FrozenDlcPlan{owner:scope.owner,login_epoch:scope.epoch,ticket,app_id:scope.app,
            request:frozen.request.clone(),installed_build:frozen.installed_build.0,
            depot_manifests:frozen.installed_depots.iter().map(|d|(d.0,d.1)).collect(),
            target_manifests:frozen.target_depots.iter().map(|d|(d.0,d.1)).collect()};
        if !plan.is_well_formed()||!plan.matches_scope(ctx.state.steam_id,ctx.state.launch_epoch)||!plan.matches_installed(g)||!plan.matches_target(&frozen.target_depots.iter().map(|d|(d.0,d.1)).collect::<Vec<_>>()){
            ctx.toast(t!("The game or its installation has changed. Return to the game and try again."));return false;
        }
        if !client.try_submit_frozen_dlc(plan){
            ctx.toast(t!("The request could not be sent. Review the changes and try again."));return false;
        }
        self.pending_dlc.insert(ticket,frozen.clone());
        ctx.toast(t!("Download requested"));
        true
    }

    pub(crate) fn apply_game_changes(&mut self, ctx: &mut Ctx, id: AppId, library: std::path::PathBuf) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if pending_change(ctx.state, id)
            || ctx.state.downloads.get(&id).is_some_and(|d| d.phase == model::DownloadPhase::Finishing)
        {
            ctx.toast(t!("Review the pending task in Downloads first."));
            return;
        }
        let running = ctx.state.downloads.get(&id).is_some_and(|d| {
            !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed) && !d.verifying()
        });
        if running {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Err(reason) = ctx.local.games.iter().find(|g| g.app_id == id && g.library == library)
                .ok_or(local::odin_storage::StorageError::GameMissing).and_then(client::download::odin::Target::update)
            {
                ctx.toast(install_storage::message(reason));
                return;
            }
            ctx.send(Command::CancelDownload { app_id: id });
        }
        self.queue_install(ctx, id, Some(library));
    }

    pub(crate) fn verify_game_quiet(&mut self, ctx: &mut Ctx, g: &InstalledGame) {
        self.verify_game_quiet_impl(ctx,g,None);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn verify_game_properties(&mut self, ctx: &mut Ctx, g: &InstalledGame, pass: Option<u64>) {
        self.verify_game_quiet_impl(ctx,g,pass);
    }
    fn verify_game_quiet_impl(&mut self, ctx: &mut Ctx, g: &InstalledGame, qa_pass: Option<u64>) {
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = qa_pass;
        if is_soundtrack_app(ctx, g.app_id) {
            ctx.toast(soundtrack_notice());
            return;
        }
        if self.is_app_busy(ctx, g.app_id) {
            ctx.toast(t!("Busy"));
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.send_native_integrity_verify(ctx, g, qa_pass); }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            ctx.send(Command::VerifyGame { game: g.clone(), steam_root: ctx.local.steam_root.clone() });
            ctx.toast(t!("Verifying files…"));
        }
    }

    /// These older entry points have no explicit copy-selection ticket. They
    /// must not silently promote the first AppID row to a chosen volume. A
    /// genuinely explicit multi-copy route uses its own scoped UI admission.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn send_native_integrity_verify(&mut self, ctx: &mut Ctx, g: &InstalledGame,
                                    controlled_pass: Option<u64>) -> bool {
        let owner = crate::offline_ui::session_owner(ctx.state);
        if owner.is_none() || owner != self.account || ctx.state.launch_epoch == 0
            || !ctx.local.incomplete_scans.is_empty()
            || !exact_legacy_verify_copy(&ctx.local.installations, &ctx.local.libraries, g) {
            ctx.toast(t!("The library changed. Review your selection and try again."));
            return false;
        }
        let Ok(volume) = local::odin_storage::scanned_library(&g.library) else {
            ctx.toast(t!("Drive unavailable"));
            return false;
        };
        let Some(request) = ctx.state.integrity_verify_request(g, ctx.local.steam_root.clone(), volume.clone()) else {
            ctx.toast(t!("The request could not be sent. Review the changes and try again."));
            return false;
        };
        if self.is_app_busy(ctx, g.app_id) {
            ctx.toast(t!("Busy"));
            return false;
        }
        self.invalidate_qa_check(g.app_id);
        self.reports.remove(&g.app_id);
        if controlled_pass.is_some() {
            // Existing isolated Tool QA may use its independently authenticated
            // pass/epoch receipt, never an ordinary UI fallback. Failed token
            // admission is a rejection, not an unscoped command or retry.
            let Some(qa_request) = self.arm_qa_check(ctx, g, controlled_pass) else {
                ctx.toast(t!("The request could not be sent. Review the changes and try again."));
                return false;
            };
            ctx.send(Command::VerifyGame { selection: Ok(volume), qa_request: Some(qa_request),
                game: g.clone(), steam_root: ctx.local.steam_root.clone() });
            return true;
        }
        self.pending_integrity_verify.insert(g.app_id, request.clone());
        ctx.send(Command::VerifyGameScoped { request });
        // Running toast only on matching worker acceptance, not dispatch.
        true
    }

    pub(crate) fn is_app_busy(&self, ctx: &Ctx, id: AppId) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.pending_integrity_verify.get(&id).is_some_and(|r|
                r.matches_context(ctx.state.steam_id, ctx.state.launch_epoch))
            || ctx.state.integrity_verifies.get(&id).is_some_and(|s|
                s.ticket.matches_context(ctx.state.steam_id, ctx.state.launch_epoch) && s.phase.active()) {
            return true;
        }
        ctx.state.playing == Some(id)
            || ctx.state.launching == Some(id)
            || self.uninstalling.contains_key(&id)
            || ctx.state.moving.contains_key(&id)
            || ctx.state.backing_up.contains_key(&id)
            || ctx.state.restoring.as_ref().is_some_and(|r| r.app_id == id)
            || ctx.state.download_queue.contains(&id)
            || ctx.state.cloud_syncing.contains(&id)
            || ctx.state.downloads.get(&id).is_some_and(|d| {
                !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)
            })
    }

    pub(crate) fn start_uninstall_bg(&mut self, ctx: &mut Ctx, egui_ctx: egui::Context, g: InstalledGame, name: String,
        #[cfg(all(target_os="linux",target_arch="aarch64"))] review:local::manage::UninstallReview) -> bool {
        let id = g.app_id;
        if is_soundtrack_app(ctx, id) {
            ctx.toast(soundtrack_notice());
            return false;
        }
        if self.is_app_busy(ctx, id) {
            return false;
        }
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let admission={
            let scope=(ctx.state.steam_id,ctx.state.launch_epoch);
            if !reviewed_uninstall_target(ctx,&g)||!review.matches(scope.0,scope.1,&g) {
                ctx.toast(t!("The game or its installation has changed. Return to the game and try again."));
                return false;
            }
            let Some(admission)=UninstallAdmission::new(scope) else{return false;};
            admission
        };
        let job = Uninstalling {
            name: name.clone(),
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            admission:admission.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            review: review.clone(),
            progress: Arc::new(Progress::default()),
            result: Arc::new(Mutex::new(None)),
        };
        let (progress, result) = (job.progress.clone(), job.result.clone());
        std::thread::spawn(move || {
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            let r=if admission.admit(){local::manage::uninstall_reviewed(&g,&progress,&review)}
                else{Err(t!("The game or its installation has changed. Return to the game and try again.").to_owned())};
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            let r = local::manage::uninstall_with(&g, &progress)
                .map(|()| local::manage::UninstallCompletion::Committed);
            *result.lock().unwrap() = Some(r);
            egui_ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
        self.uninstalling.insert(id, job);
        ctx.toast(t!("Uninstalling…"));
        true
    }

    fn current_update_dispatch_frame(&self) -> u64 {
        self.egui.as_ref().map(|e| e.cumulative_frame_nr()).unwrap_or(0)
    }

    fn prune_update_dispatch_inflight(&mut self, state: &client::State, frame: u64) {
        let has_egui = self.egui.is_some();
        self.update_dispatch_inflight.retain(|_, (owner, epoch, recorded, _)| {
            *owner == state.steam_id
                && *epoch == state.launch_epoch
                && (!has_egui || (*recorded..=recorded.saturating_add(1)).contains(&frame))
        });
    }

    fn copy_volume_hint(&self, ctx: &Ctx, library: &std::path::Path) -> String {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mount = local::odin_storage::scanned_library(library)
            .ok()
            .map(|id| id.mount_point().to_path_buf());
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let mount: Option<PathBuf> = None;
        copy_update_plans::base_volume_label(library, &ctx.local.steam_root, mount.as_deref())
    }

    fn toast_copy_update_outcome(&self, ctx: &mut Ctx, outcome: &CopyUpdateOutcome) {
        match outcome {
            CopyUpdateOutcome::Queued { app_id: _, library: _ } => {}
            CopyUpdateOutcome::DeferredSameAppActive {
                app_id,
                library,
                active_library,
            } => {
                if ctx.state.downloads.get(app_id).is_some_and(|d| d.verifying()) {
                    ctx.toast(t!("Review the pending task in Downloads first."));
                } else if active_library
                    .as_deref()
                    .is_some_and(|active| active != library.as_path())
                {
                    let hint = self.copy_volume_hint(ctx, library);
                    ctx.toast(format!(
                        "{hint} · {}",
                        t!("Wait for the download to finish first."),
                    ));
                } else {
                    ctx.toast(t!("Wait for the download to finish first."));
                }
            }
            CopyUpdateOutcome::Rejected {
                app_id: _,
                library,
                reason,
            } => match reason {
                CopyUpdateReject::Soundtrack => ctx.toast(soundtrack_notice()),
                CopyUpdateReject::HeldRequiresReview => {
                    ctx.toast(t!("Review the pending task in Downloads first."));
                }
                CopyUpdateReject::AppBusy => ctx.toast(t!("Busy")),
                CopyUpdateReject::IncompleteScan | CopyUpdateReject::DuplicateOrAmbiguousCopy => {
                    ctx.toast(t!("The library changed. Review your selection and try again."));
                }
                CopyUpdateReject::MissingMount => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    ctx.toast(install_storage::message(
                        local::odin_storage::scanned_library(library)
                            .err()
                            .unwrap_or(local::odin_storage::StorageError::Unavailable),
                    ));
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    {
                        let _ = library;
                        ctx.toast(t!("The library changed. Review your selection and try again."));
                    }
                }
                CopyUpdateReject::CopyMissing => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    ctx.toast(install_storage::message(
                        local::odin_storage::StorageError::GameMissing,
                    ));
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    ctx.toast(t!("The library changed. Review your selection and try again."));
                }
                CopyUpdateReject::UnsafeDirectory => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    ctx.toast(install_storage::message(
                        local::odin_storage::StorageError::UnsafeDirectory,
                    ));
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    ctx.toast(t!("The library changed. Review your selection and try again."));
                }
                CopyUpdateReject::BranchMismatch => {
                    ctx.toast(t!(
                        "The game or its installation has changed. Return to the game and try again."
                    ));
                }
                // `queue_install_as` already emitted the exact `Target::update` storage error.
                CopyUpdateReject::TargetUnavailable => {}
            },
        }
    }

    /// Validate and enqueue a single explicit copy update while preserving the
    /// actor's per-AppID single-writer queue and giving clear conflict or rejection
    /// feedback across multi-copy single-update and Update-All flows.
    pub(crate) fn try_queue_update_copy(
        &mut self,
        ctx: &mut Ctx,
        id: AppId,
        library: std::path::PathBuf,
    ) -> CopyUpdateOutcome {
        let outcome = self.try_queue_update_copy_inner(ctx, id, library);
        self.toast_copy_update_outcome(ctx, &outcome);
        outcome
    }

    fn try_queue_update_copy_inner(
        &mut self,
        ctx: &mut Ctx,
        id: AppId,
        library: std::path::PathBuf,
    ) -> CopyUpdateOutcome {
        if is_soundtrack_app(ctx, id) {
            return CopyUpdateOutcome::Rejected {
                app_id: id,
                library,
                reason: CopyUpdateReject::Soundtrack,
            };
        }
        if ctx.state.download_held(id) {
            return CopyUpdateOutcome::Rejected {
                app_id: id,
                library,
                reason: CopyUpdateReject::HeldRequiresReview,
            };
        }
        let frame = self.current_update_dispatch_frame();
        self.prune_update_dispatch_inflight(ctx.state, frame);
        if let Some((_, _, _, active_lib)) = self.update_dispatch_inflight.get(&id).cloned() {
            return CopyUpdateOutcome::DeferredSameAppActive {
                app_id: id,
                library,
                active_library: Some(active_lib),
            };
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let active_worker = ctx.state.held.worker().is_some_and(|(app, _)| app == id);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let active_worker = false;
        let active_transfer = ctx.state.downloads.get(&id).is_some_and(|d| {
            !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)
        });
        if ctx.state.download_queue.contains(&id) || active_transfer || active_worker {
            let active_library = ctx
                .state
                .downloads
                .get(&id)
                .and_then(|d| d.install_dir.as_deref())
                .and_then(local::library_of_install_dir);
            return CopyUpdateOutcome::DeferredSameAppActive {
                app_id: id,
                library,
                active_library,
            };
        }
        if self.is_app_busy(ctx, id) {
            return CopyUpdateOutcome::Rejected {
                app_id: id,
                library,
                reason: CopyUpdateReject::AppBusy,
            };
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let inventory = if ctx.local.installations.iter().any(|g| g.app_id == id) {
                &ctx.local.installations
            } else {
                &ctx.local.games
            };
            let copy = match copy_update_plans::resolve_exact_copy(
                inventory,
                &ctx.local.libraries,
                &ctx.local.incomplete_scans,
                id,
                &library,
                true,
                true,
                &|p| local::odin_storage::scanned_library(p).ok().map(copy_update_plans::volume_witness),
            ) {
                Ok((copy, _)) => copy,
                Err(reason) => {
                    return CopyUpdateOutcome::Rejected { app_id: id, library, reason };
                }
            };
            let selected = self.games.get(&id).map(|s| s.branch.as_str()).unwrap_or("");
            if !selected.is_empty() {
                let observed = local::manage::installed_build(copy);
                if !copy_update_plans::generic_branch_matches(selected, Some(&observed)) {
                    return CopyUpdateOutcome::Rejected {
                        app_id: id,
                        library,
                        reason: CopyUpdateReject::BranchMismatch,
                    };
                }
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let fallback_libs: Vec<PathBuf>;
            let libraries: &[PathBuf] = if ctx.local.libraries.is_empty() {
                fallback_libs = ctx.local.games.iter().map(|g| g.library.clone()).collect();
                &fallback_libs
            } else {
                &ctx.local.libraries
            };
            let copy = match copy_update_plans::resolve_exact_copy(
                &ctx.local.games,
                libraries,
                &[],
                id,
                &library,
                false,
                false,
                &|_| None,
            ) {
                Ok((copy, _)) => copy,
                Err(reason) => {
                    return CopyUpdateOutcome::Rejected { app_id: id, library, reason };
                }
            };
            let selected = self.games.get(&id).map(|s| s.branch.as_str()).unwrap_or("");
            if !selected.is_empty() {
                let observed = local::manage::installed_build(copy);
                if observed.0 != 0
                    && !copy_update_plans::generic_branch_matches(selected, Some(&observed))
                {
                    return CopyUpdateOutcome::Rejected {
                        app_id: id,
                        library,
                        reason: CopyUpdateReject::BranchMismatch,
                    };
                }
            }
        }

        let queued = self.queue_install_as(
            ctx,
            id,
            Some(library.clone()),
            String::new(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            false,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            None,
        );
        if queued {
            self.update_dispatch_inflight.insert(
                id,
                (ctx.state.steam_id, ctx.state.launch_epoch, frame, library.clone()),
            );
            CopyUpdateOutcome::Queued { app_id: id, library }
        } else {
            CopyUpdateOutcome::Rejected {
                app_id: id,
                library,
                reason: CopyUpdateReject::TargetUnavailable,
            }
        }
    }

    pub(crate) fn queue_update_game(&mut self, ctx: &mut Ctx, id: AppId, library: std::path::PathBuf) {
        let _ = self.try_queue_update_copy(ctx, id, library);
    }

    #[cfg(test)]
    pub(crate) fn queue_update_all(
        &mut self,
        ctx: &mut Ctx,
        rows: &[(AppId, String, u64, std::path::PathBuf, bool)],
    ) -> Vec<CopyUpdateOutcome> {
        rows.iter()
            .map(|(id, _, _, path, _)| self.try_queue_update_copy(ctx, *id, path.clone()))
            .collect()
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn games_needing_update(&mut self, ctx: &Ctx) -> Vec<(AppId, String, u64, std::path::PathBuf, bool)> {
        let busy = |id: AppId| {
            ctx.state
                .downloads
                .get(&id)
                .is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
                || ctx.state.download_queue.contains(&id)
                || ctx.state.download_held(id)
        };
        let fallback_libs: Vec<PathBuf>;
        let libraries: &[PathBuf] = if ctx.local.libraries.is_empty() {
            fallback_libs = ctx.local.games.iter().map(|g| g.library.clone()).collect();
            &fallback_libs
        } else {
            &ctx.local.libraries
        };
        let observed_by_copy: Vec<((AppId, PathBuf, PathBuf), Option<(u64, String)>)> = ctx
            .local
            .games
            .iter()
            .filter(|g| !is_soundtrack_app(ctx, g.app_id) && !busy(g.app_id))
            .map(|g| {
                let (build, branch) = self.cached_build(g);
                let sample = (build != 0).then(|| (build, branch.to_owned()));
                ((g.app_id, g.library.clone(), g.install_dir.clone()), sample)
            })
            .collect();
        let input = copy_update_plans::CopyPlanInput {
            all_copies: &ctx.local.games,
            preferred_games: &ctx.local.games,
            libraries,
            incomplete_scans: &[],
            steam_root: &ctx.local.steam_root,
            online: ctx.state.online(),
            strict_layout: false,
            require_volume: false,
            allow_catalog_available: true,
        };
        let candidates = copy_update_plans::plan_copy_updates(
            &input,
            |id| is_soundtrack_app(ctx, id) || busy(id),
            |id| ctx.state.apps.as_ref().and_then(|apps| apps.get(&id)),
            |id, fallback| ctx.state.app_name(id).unwrap_or(fallback).to_owned(),
            |id| self.games.get(&id).map(|s| s.branch.as_str()).unwrap_or(""),
            &|_| None,
            |g| {
                observed_by_copy
                    .iter()
                    .find(|((id, lib, dir), _)| {
                        *id == g.app_id && lib == &g.library && dir == &g.install_dir
                    })
                    .and_then(|(_, sample)| sample.clone())
            },
        );
        candidates.iter().map(CopyUpdateCandidate::to_update_row).collect()
    }
}

#[derive(Clone, Default)]
pub(crate) struct GameManageSnapshot {
    pub favorite: bool,
    pub hidden: bool,
    pub cloud_off: bool,
    pub overlay_on: bool,
    pub auto_update: u8,
    pub background: u8,
    pub branch: String,
    pub language: String,
    pub disabled_dlc: BTreeSet<AppId>,
    pub enabled_dlc: BTreeSet<AppId>,
    pub dlc_pending: bool,
    pub uninstalling: bool,
    pub verify_report: Option<(usize, usize, bool)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub qa_verify_seq: Option<client::VerifyQaRequest>,
}

fn uninstall_block(state: &client::State, uninstalling: bool, id: AppId) -> Option<&'static str> {
    if state.playing == Some(id) || state.launching == Some(id) {
        return Some(t!("Close the game first."));
    }
    if state.cloud_syncing.contains(&id) {
        return Some(t!("Syncing Steam Cloud…"));
    }
    if state.download_queue.contains(&id)
        || state
            .downloads
            .get(&id)
            .is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
    {
        return Some(t!("Wait for the download to finish first."));
    }
    if uninstalling
        || state.moving.contains_key(&id)
        || state.backing_up.contains_key(&id)
        || state.restoring.as_ref().is_some_and(|r| r.app_id == id)
    {
        return Some(t!("Busy"));
    }
    None
}

#[cfg(test)]
#[test]
fn w33_uninstall_admission_is_once_and_revocable_before_worker() {
    assert!(UninstallAdmission::new((0,9)).is_none());
    assert!(UninstallAdmission::new((7,0)).is_none());
    let ticket=UninstallAdmission::new((7,9)).unwrap();
    let worker=ticket.clone();ticket.revoke();assert!(!worker.admit());
    let fresh=UninstallAdmission::new((7,10)).unwrap();
    assert!(fresh.admit());assert!(!fresh.admit());
    fresh.revoke();assert!(!fresh.admit());
}

#[cfg(test)]
#[test]
fn w33_m409_same_review_is_revoked_after_admission_on_scope_retirement() {
    use std::cell::Cell;

    let original = (7, 9);
    for (context, session_retired) in [(original, false), ((8, 9), false), ((7, 10), false), (original, true)] {
        let ticket = UninstallAdmission::new(original).unwrap();
        let worker = ticket.clone();
        assert!(worker.admit());
        let review_revoked = Cell::new(false);
        ticket.retire_for_context(context, session_retired, || review_revoked.set(true));
        assert_eq!(review_revoked.get(), context != original || session_retired);
        assert!(!worker.admit());
    }

    let queued = UninstallAdmission::new(original).unwrap();
    let review_revoked = Cell::new(false);
    queued.retire_for_context((7, 10), false, || review_revoked.set(true));
    assert!(review_revoked.get());
    assert!(!queued.admit());
}

#[cfg(test)]
#[test]
fn w33_uninstall_copy_never_adopts_same_app_on_another_library_or_directory() {
    let row=|library:&str,dir:&str|InstalledGame{app_id:42,name:"fixture".into(),library:PathBuf::from(library),
        install_dir:PathBuf::from(dir),state:model::InstallState::Installed,size_on_disk:0,last_updated:None,
        last_update_bytes:None,last_played:None,playtime_minutes:None};
    let original=row("A","A/game");let other=row("B","B/game");
    assert!(exact_uninstall_copy(&original,[&original,&other].into_iter()));
    assert!(!exact_uninstall_copy(&original,[&other].into_iter()));
    assert!(!exact_uninstall_copy(&original,[&original,&original].into_iter()));
    let changed=row("A","A/replacement");assert!(!exact_uninstall_copy(&original,[&changed].into_iter()));
    // Multiple copies do not become absence proof just because one was removed.
    assert!(!app_shortcut_cleanup_allowed(42,Some(std::slice::from_ref(&other)),true,true));
    assert!(!app_shortcut_cleanup_allowed(42,None,true,true));
    assert!(!app_shortcut_cleanup_allowed(42,Some(&[]),false,true));
    assert!(!app_shortcut_cleanup_allowed(42,Some(&[]),true,false));
    assert!(app_shortcut_cleanup_allowed(42,Some(&[]),true,true));
}

#[cfg(test)]
#[test]
fn uninstall_block_guards_all_active_operations() {
    let mut state = client::State::default();
    assert!(uninstall_block(&state, false, 42).is_none());
    assert!(uninstall_block(&state, true, 42).is_some());

    state.playing = Some(42);
    assert!(uninstall_block(&state, false, 42).is_some());
    assert!(uninstall_block(&state, false, 7).is_none());
    state.playing = None;

    state.launching = Some(42);
    assert!(uninstall_block(&state, false, 42).is_some());
    state.launching = None;

    state.cloud_syncing.insert(42);
    assert!(uninstall_block(&state, false, 42).is_some());
    state.cloud_syncing.clear();

    state.moving.insert(42, client::state::TransferProgress { done_bytes: 0, total_bytes: 10 });
    assert!(uninstall_block(&state, false, 42).is_some());
    state.moving.clear();

    state.backing_up.insert(42, client::state::TransferProgress { done_bytes: 0, total_bytes: 10 });
    assert!(uninstall_block(&state, false, 42).is_some());
    state.backing_up.clear();

    state.restoring = Some(client::state::RestoreProgress {
        app_id: 42,
        name: "Game".into(),
        done_bytes: 0,
        total_bytes: 10,
    });
    assert!(uninstall_block(&state, false, 42).is_some());
    assert!(uninstall_block(&state, false, 7).is_none());
    state.restoring = None;

    state.downloads.insert(
        42,
        model::DownloadStatus {
            app_id: 42,
            phase: model::DownloadPhase::Verifying,
            ..Default::default()
        },
    );
    assert!(uninstall_block(&state, false, 42).is_some());
    state.downloads.get_mut(&42).unwrap().phase = model::DownloadPhase::Done;
    assert!(uninstall_block(&state, false, 42).is_none());
}

#[cfg(test)]
fn w24_family_test_state() -> client::State {
    w24_family_test_state_at_epoch(None)
}

#[cfg(test)]
fn w24_family_test_state_at_epoch(epoch: Option<u64>) -> client::State {
    use model::{Family, FamilyMember, FamilyRole, FamilyStatus, SharedApp};
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    // Publish the login epoch before family evidence. A new epoch revokes the
    // previous catalogue and inventory generation, even for the same owner.
    if let Some(epoch) = epoch {
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch });
    }
    state.apply(&client::Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
    state.apply(&client::Event::Family { steam_id: 7, result: Ok(FamilyStatus {
        role: FamilyRole::Adult,
        family: Some(Family { id: 42, shared_available: true,
            members: [7, 8, 9, 10].into_iter().map(|steam_id| FamilyMember {
                steam_id, role: FamilyRole::Adult, ..Default::default()
            }).collect(),
            shared: vec![
                SharedApp { app_id: 200, owners: vec![8], ..Default::default() },
                SharedApp { app_id: 201, owners: vec![8, 9], ..Default::default() },
                SharedApp { app_id: 202, owners: vec![7, 8], ..Default::default() },
            ],
            preferred: vec![(201, 8), (202, 8)],
            ..Default::default()
        }), ..Default::default()
    }) });
    state
}

#[cfg(test)]
fn w24_family_report(state: &mut client::State, app_id: AppId, playing: &[(SteamId, SteamId)]) {
    state.apply(&client::Event::FamilyRunningApps { steam_id: 7, family_id: 42,
        apps: vec![model::FamilyRunningApp { app_id, playing_members: playing.iter()
            .map(|&(member, owner)| model::FamilyPlayingMember { member, owner }).collect() }],
    });
}

#[cfg(test)]
#[test]
fn w24_family_launch_gate_rechecks_sole_occupancy_and_generation() {
    use FamilyLaunchBlock::*;
    let mut state = w24_family_test_state();
    w24_family_report(&mut state, 200, &[]);
    assert_eq!(family_launch_block(&state, 200), None);
    // The first failed launch did not reserve this copy; retry must see the later report.
    w24_family_report(&mut state, 200, &[(10, 8)]);
    assert_eq!(family_launch_block(&state, 200), Some(AllCopiesInUse));
    assert_eq!(family_launch_block(&state, 999), None);
    w24_family_report(&mut state, 200, &[]);
    assert_eq!(family_launch_block(&state, 200), None);
    w24_family_report(&mut state, 200, &[(10, 8)]);
    assert_eq!(family_launch_block(&state, 200), Some(AllCopiesInUse));
    // Stale generation cannot masquerade as live occupancy; ordinary games stay unaffected.
    state.apply(&client::Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
    assert_eq!(family_launch_block(&state, 200), None);
    assert_eq!(family_launch_block(&state, 999), None);
    state.apply(&client::Event::LoggedIn { steam_id: 11, account: "other-fixture".into() });
    assert_eq!(family_launch_block(&state, 200), None);
}

#[cfg(test)]
#[test]
fn w33_held_cloud_continuation_rechecks_preferred_and_all_busy_without_touching_manual_review() {
    use FamilyLaunchBlock::*;
    let mut state=w24_family_test_state_at_epoch(Some(9));
    assert_eq!(state.launch_epoch,9);
    let scope=client::LaunchScope{owner:state.steam_id,login_epoch:state.launch_epoch,
        app_id:201,turn:71,phase:client::LaunchPhase::Cloud};
    state.apply(&client::Event::LaunchScoped{scope,outcome:client::LaunchOutcome::Begun});
    state.apply(&client::Event::LaunchScoped{scope,outcome:client::LaunchOutcome::HeldCloudReview});
    assert!(state.matches_applied_launch_outcome(&scope,&client::LaunchOutcome::HeldCloudReview));
    w24_family_report(&mut state,201,&[]);
    assert_eq!(family_cloud_resume_block(&state,Some(scope)),None);
    w24_family_report(&mut state,201,&[(10,8)]);
    assert_eq!(family_launch_block(&state,201),Some(PreferredLenderBusy));
    assert_eq!(family_cloud_resume_block(&state,Some(scope)),Some(PreferredLenderBusy));
    assert_eq!(family_cloud_resume_block(&state,None),None);
    assert_eq!(family_cloud_resume_block(&state,Some(client::LaunchScope{turn:70,..scope})),None);
    w24_family_report(&mut state,201,&[(10,8),(9,9)]);
    assert_eq!(family_cloud_resume_block(&state,Some(scope)),Some(AllCopiesInUse));
    w24_family_report(&mut state,201,&[(9,9)]);
    assert_eq!(family_cloud_resume_block(&state,Some(scope)),None);
}

#[cfg(test)]
#[test]
fn w24_family_launch_gate_never_substitutes_busy_preferred_or_personal_copy() {
    use FamilyLaunchBlock::*;
    let mut state = w24_family_test_state();
    w24_family_report(&mut state, 201, &[(10, 8)]);
    assert_eq!(family_launch_block(&state, 201), Some(PreferredLenderBusy));
    w24_family_report(&mut state, 201, &[(10, 8), (9, 9)]);
    assert_eq!(family_launch_block(&state, 201), Some(AllCopiesInUse));
    w24_family_report(&mut state, 201, &[(9, 9)]);
    assert_eq!(family_launch_block(&state, 201), None);
    w24_family_report(&mut state, 202, &[(10, 7)]);
    assert_eq!(family_launch_block(&state, 202), Some(PreferredLenderBusy));
    w24_family_report(&mut state, 202, &[(10, 8)]);
    assert_eq!(family_launch_block(&state, 202), None);
    state.apply(&client::Event::Link(client::Link::Offline));
    assert_eq!(family_launch_block(&state, 202), None);
}

#[test]
fn w52_final_family_copy_notice_uses_actual_required_copy_and_fresh_report() {
    use client::family::{self,CopySource,Ownership};
    use FamilyLaunchBlock::*;
    let mut state=w24_family_test_state();
    w24_family_report(&mut state,202,&[(10,7)]);
    let block=family_launch_block(&state,202).expect("the occupied personal copy blocks");
    assert_eq!(block,PreferredLenderBusy);
    let status=family::inspect(&state,202);
    assert!(matches!(&status.ownership,Ownership::Owned{preferred_lender:Some(8),..}));
    let occupancy=family::copy_occupancy(&state,202).expect("fresh test report");
    assert_eq!(final_launch_copy_title(block,Some(7),&status,Some(&occupancy)),t!("Your copy is in use"));
    assert_eq!(block.final_launch_reason(&state,202),t!("Your copy is in use"));
    let own=block.final_launch_notice(&state,202);
    assert!(own.starts_with(t!("Your copy is in use")));
    assert!(!own.contains(t!("Preferred copy in use")));
    assert!(!own.contains(t!("View copies")));
    assert!(own.contains(t!("Game details")));
    // Loss of display freshness does not lift the existing negative gate.
    assert_eq!(final_launch_copy_title(block,Some(7),&status,None),t!("Copy availability unknown"));
    assert_eq!(family_launch_block(&state,202),Some(block));
    assert_eq!(final_launch_copy_title(block,None,&status,Some(&occupancy)),t!("Copy availability unknown"));
    let mut contradictory=status.clone();
    contradictory.ownership=Ownership::Unknown;
    assert_eq!(final_launch_copy_title(block,Some(7),&contradictory,Some(&occupancy)),t!("Copy availability unknown"));

    w24_family_report(&mut state,201,&[(10,8)]);
    let block=family_launch_block(&state,201).expect("explicit preferred occupied");
    assert_eq!(block,PreferredLenderBusy);
    let status=family::inspect(&state,201);
    let occupancy=family::copy_occupancy(&state,201).expect("fresh borrowed report");
    assert_eq!(block.final_launch_reason(&state,201),t!("Preferred copy in use"));
    let borrowed=block.final_launch_notice(&state,201);
    assert!(borrowed.starts_with(t!("Preferred copy in use")));
    assert!(borrowed.contains(t!("Game details")));
    assert!(!borrowed.contains(t!("View copies")));
    let mut unconfirmed=status.clone();
    unconfirmed.source=CopySource::Multiple;
    assert_eq!(final_launch_copy_title(block,Some(7),&unconfirmed,Some(&occupancy)),t!("Copy availability unknown"));
    if let Ownership::Borrowed{preferred_selected,..}=&mut unconfirmed.ownership{*preferred_selected=false;}
    unconfirmed.source=CopySource::Preferred(8);
    assert_eq!(final_launch_copy_title(block,Some(7),&unconfirmed,Some(&occupancy)),t!("Copy availability unknown"));
    w24_family_report(&mut state,201,&[(10,8),(9,9)]);
    assert_eq!(family_launch_block(&state,201),Some(AllCopiesInUse));
    assert_eq!(AllCopiesInUse.final_launch_reason(&state,201),t!("All family copies in use"));
    assert_eq!(AllCopiesInUse.final_launch_notice(&state,201),AllCopiesInUse.notice());
    w24_family_report(&mut state,201,&[(9,9)]);
    assert_eq!(family_launch_block(&state,201),None);
    // A stale saved block does not confer a current copy attribution.
    assert_eq!(AllCopiesInUse.final_launch_reason(&state,201),t!("Copy availability unknown"));
}

#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
#[test]
fn w52_final_family_copy_notice_actual_launch_dispatch_is_still_inert() {
    for (id,owner,expected) in [(202,7,t!("Your copy is in use")),
        (201,8,t!("Preferred copy in use"))] {
        let game=InstalledGame{app_id:id,name:"Fixture".into(),
            install_dir:"w52-family-no-game".into(),library:"w52-family-no-library".into(),
            size_on_disk:0,last_updated:None,last_update_bytes:None,last_played:None,
            playtime_minutes:None,state:model::InstallState::Installed};
        let mut state=w24_family_test_state();
        w24_family_report(&mut state,id,&[(10,owner)]);
        let mut lib=Library::default();
        let local=local::LocalState{games:vec![game],..Default::default()};
        let theme=Theme::default();
        let mut registry=extensions::Registry::default();
        let mut actions=Vec::new();
        let (tx,mut commands)=tokio::sync::mpsc::unbounded_channel();
        let client=client::Client::from_sender(tx);
        {
            let mut ctx=Ctx::new(&state,&local,&theme,1.0,&client,&mut registry,&mut actions);
            lib.run_main_action(&mut ctx,id);
        }
        assert!(commands.try_recv().is_err(),"negative gate emits neither launch nor preference write");
        assert!(matches!(actions.as_slice(),[extensions::Action::Toast(text)]
            if text.starts_with(expected) && text.contains(t!("Game details")) && !text.contains(t!("View copies"))));
    }
}

#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
#[test]
fn w24_family_launch_block_sends_no_launch_and_preserves_stop() {
    let id = 200;
    let game = InstalledGame { app_id: id, name: "Fixture".into(),
        install_dir: "w24-family-no-game".into(), library: "w24-family-no-library".into(),
        size_on_disk: 0, last_updated: None, last_update_bytes: None, last_played: None,
        playtime_minutes: None, state: model::InstallState::Installed, };
    let mut lib = Library::default();
    let mut state = w24_family_test_state();
    w24_family_report(&mut state, id, &[(10, 8)]);
    let local = local::LocalState { games: vec![game], ..Default::default() };
    let theme = Theme::default();
    let mut registry = extensions::Registry::default();
    let mut actions = Vec::new();
    let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let client = client::Client::from_sender(tx);
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.run_main_action(&mut ctx, id);
    }
    assert!(commands.try_recv().is_err());
    assert!(matches!(actions.as_slice(), [extensions::Action::Toast(text)]
        if *text == FamilyLaunchBlock::AllCopiesInUse.notice()));
    actions.clear();
    state.playing = Some(id);
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.run_main_action(&mut ctx, id);
    }
    if client::STANDALONE_ARM && state.account != "demo" {
        assert!(matches!(actions.as_slice(), [extensions::Action::Toast(text)] if text == t!("Unavailable")));
        actions.clear();
    } else {
        assert!(matches!(commands.try_recv(), Ok(Command::StopGame { app_id }) if app_id == id));
        assert!(actions.is_empty());
    }
    assert!(commands.try_recv().is_err());
    // Released copy follows the unchanged ordinary launch path, not Stop or a replacement.
    state.playing = None;
    w24_family_report(&mut state, id, &[]);
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.run_main_action(&mut ctx, id);
    }
    assert!(matches!(commands.try_recv(), Ok(Command::Launch { app_id, install_dir, .. })
        if app_id == id && install_dir == std::path::Path::new("w24-family-no-game")));
    assert!(commands.try_recv().is_err());
    assert!(matches!(actions.as_slice(), [extensions::Action::LibraryLaunchSent(x)] if *x == id));
}

#[cfg(test)]
#[test]
fn w177_bp_play_sends_one_launch_and_opens_the_progress_card() {
    let id = 42;
    let dir = std::path::PathBuf::from("w177-no-game");
    let game = InstalledGame {
        app_id: id, name: "Fixture".into(), install_dir: dir.clone(), library: "w177-no-library".into(),
        size_on_disk: 0, last_updated: None, last_update_bytes: None, last_played: None,
        playtime_minutes: None, state: model::InstallState::Installed,
    };
    let mut lib = Library::default();
    let state = client::State::default();
    let local = local::LocalState { games: vec![game.clone()], ..Default::default() };
    let theme = Theme::default();
    let mut registry = extensions::Registry::default();
    let mut actions = Vec::new();
    let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let client = client::Client::from_sender(tx);
    let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
    // BP Play uses this entry point; our receiver never starts a game process.
    lib.run_main_action(&mut ctx, id);
    assert!(matches!(commands.try_recv(), Ok(Command::Launch { app_id, install_dir, .. }) if app_id == id && install_dir == dir));
    assert!(commands.try_recv().is_err());
    assert!(matches!(actions.as_slice(), [extensions::Action::LibraryLaunchSent(x)] if *x == id));

    // Host BP preserves Stop. An unscoped native activation cannot obtain
    // a new review ticket, and never launches or stops anything here.
    actions.clear();
    let mut running = state;
    running.playing = Some(id);
    let mut ctx = Ctx::new(&running, &local, &theme, 1.0, &client, &mut registry, &mut actions);
    lib.run_main_action(&mut ctx, id);
    if client::STANDALONE_ARM && running.account != "demo" {
        assert!(commands.try_recv().is_err());
        assert!(matches!(actions.as_slice(), [extensions::Action::Toast(text)] if text == t!("Unavailable")));
    } else {
        assert!(matches!(commands.try_recv(), Ok(Command::StopGame { app_id }) if app_id == id));
        assert!(actions.is_empty());
    }

    let mut popup = None;
    crate::launch_popup::on_library_launch_sent(&mut popup, false, id, &game.name, 0.0);
    assert!(popup.is_none());
    crate::launch_popup::on_library_launch_sent(&mut popup, true, id, &game.name, 1.0);
    crate::launch_popup::on_library_launch_sent(&mut popup, true, id, &game.name, 2.0);
    let p = popup.unwrap();
    assert_eq!((p.app_id, p.name.as_str(), p.since), (id, "Fixture", 1.0));
    assert!(matches!(p.stage, crate::launch_popup::Stage::Launching));
}

#[cfg(test)]
#[test]
fn collections_rev_and_borrowed_getters_track_mutations() {
    let mut lib = Library::default();
    let r0 = lib.collections_rev();
    assert!(lib.favorites().is_empty());
    assert!(lib.hidden().is_empty());

    let (tx, _commands) = tokio::sync::mpsc::unbounded_channel();
    let client = client::Client::from_sender(tx);
    let state = client::State::default();
    let local = local::LocalState::default();
    let theme = Theme::default();
    let mut registry = extensions::Registry::default();
    let mut actions = Vec::new();
    let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);

    assert!(lib.toggle_favorite(&mut ctx, 100));
    let r1 = lib.collections_rev();
    assert_ne!(r1, r0);
    assert_eq!(lib.favorites(), &lib.favorites_set());
    assert!(lib.favorites().contains(&100));

    assert!(lib.toggle_hidden(&mut ctx, 200));
    let r2 = lib.collections_rev();
    assert_ne!(r2, r1);
    assert_eq!(lib.hidden(), &lib.hidden_set());
    assert!(lib.hidden().contains(&200));

    lib.collections.push(Collection {
        name: "Test".into(),
        games: [100].into_iter().collect(),
        steam_id: None,
    });
    lib.delete_collection(0);
    assert_ne!(lib.collections_rev(), r2);
}

#[cfg(test)]
#[test]
fn c05_05_format_shortcut_error_covers_os_failures_and_redacts_paths() {
    // Missing executable and working directory.
    let prog = format_shortcut_error("program file unavailable: /home/odin/Games/demo.sh");
    assert_eq!(prog, t!("Program not found. Reconnect the drive or edit the program path in Aurora’s desktop library."));
    assert!(!prog.contains("/home/odin"));

    let cwd = format_shortcut_error("working directory not found: /run/media/sdcard/work");
    assert_eq!(cwd, t!("Start folder not found. Reconnect the drive or edit the start folder in Aurora’s desktop library."));
    assert!(!cwd.contains("/run/media"));

    // Permission denied (EACCES / EPERM / OS message).
    for raw in [
        "couldn't start /home/odin/game: Permission denied (os error 13)",
        "EACCES: /run/media/sd/bin/run",
        "Access is denied. (os error 5) C:\\Games\\app.exe",
    ] {
        let out = format_shortcut_error(raw);
        assert_eq!(out, t!("File permission denied. Check folder access rights."), "raw={raw}");
        assert!(!contains_raw_path(&out), "path leaked in {out:?}");
    }

    // ENOENT / Exec format error / Is a directory / generic spawn failure.
    for raw in [
        "No such file or directory (os error 2): /home/odin/missing",
        "Exec format error (os error 8) for /run/media/sd/win.exe",
        "Is a directory (os error 21): /home/odin/dir",
        "couldn't start /home/odin/app: unknown spawn failure",
        "",
    ] {
        let out = format_shortcut_error(raw);
        assert_eq!(out, t!("Shortcut launch failed. Check the program path and permissions."), "raw={raw}");
        assert!(!contains_raw_path(&out), "path leaked in {out:?}");
    }

    // Timeout.
    let timeout = format_shortcut_error("launch timed out waiting for /home/odin/helper");
    assert_eq!(timeout, t!("request timed out"));
    assert!(!timeout.contains("/home/odin"));

    // Unknown error containing a raw Unix/Windows/UNC path must be redacted.
    for raw in [
        "unexpected failure opening /home/deck/.local/share/secret.bin",
        "unexpected failure opening /run/media/mmcblk0p1/SteamLibrary/foo",
        "unexpected failure opening C:\\Users\\Alice\\game.exe",
        "unexpected failure opening \\\\nas\\share\\game.exe",
    ] {
        let out = format_shortcut_error(raw);
        assert_eq!(out, t!("Shortcut launch failed. Check the program path and permissions."), "raw={raw}");
        assert!(!contains_raw_path(&out), "path leaked in {out:?}");
    }
}

#[cfg(test)]
#[test]
fn c05_05_format_generic_io_error_translates_os_errors_and_redacts_paths() {
    assert_eq!(
        format_generic_io_error("Permission denied (os error 13) on /home/odin/.config/aurora"),
        t!("File permission denied. Check folder access rights.")
    );
    assert_eq!(
        format_generic_io_error("EACCES opening /run/media/sd/file"),
        t!("File permission denied. Check folder access rights.")
    );
    assert_eq!(
        format_generic_io_error("No such file or directory (os error 2): /run/media/sd/missing"),
        t!("The selected storage device is unavailable.")
    );
    assert_eq!(
        format_generic_io_error("Is a directory (os error 21): /home/odin/games"),
        t!("The selected storage device is unavailable.")
    );
    assert_eq!(
        format_generic_io_error("operation timed out (ETIMEDOUT)"),
        t!("request timed out")
    );
    assert_eq!(
        format_generic_io_error("Read-only file system (os error 30)"),
        t!("This drive is read-only")
    );
    assert_eq!(
        format_generic_io_error("No space left on device (os error 28)"),
        t!("This drive is full")
    );
    assert_eq!(
        format_generic_io_error("connection refused"),
        t!("Connection error")
    );

    // Arbitrary error embedding a raw host path never leaks the path.
    let redacted = format_generic_io_error("corrupt metadata at /home/odin/.local/share/aurora/state.json");
    assert_eq!(redacted, t!("Check your connection, game access and pending file operations."));
    assert!(!redacted.contains("/home/odin"));
    assert!(!contains_raw_path(&redacted));

    // Known safe validation message without paths passes through tr_dyn intact.
    assert_eq!(
        format_generic_io_error("Cover image file not found."),
        i18n::tr_dyn("Cover image file not found.")
    );
}

#[cfg(test)]
mod w93_a2_plugin_shortcut_tests {
    use super::*;

    fn sample_vdf(app_id: u32, name: &str, exe: &str) -> Vec<u8> {
        let mut bytes = b"\x00shortcuts\x00\x000\x00\x02appid\x00".to_vec();
        bytes.extend_from_slice(&app_id.to_le_bytes());
        for (k, v) in [
            ("AppName", name),
            ("Exe", exe),
            ("StartDir", "/synthetic-vdf"),
            ("LaunchOptions", "--from-vdf"),
        ] {
            bytes.push(0x01);
            bytes.extend_from_slice(k.as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(v.as_bytes());
            bytes.push(0);
        }
        bytes.extend_from_slice(&[0x08, 0x08, 0x08]);
        bytes
    }

    fn plugin_row(
        app_id: u32,
        name: &str,
        exe: &str,
        start_dir: &str,
        launch_options: &str,
        icon: &str,
        plugin: &str,
    ) -> (local::shortcuts::Shortcut, local::shortcuts::ShortcutOrigin) {
        (
            local::shortcuts::Shortcut {
                name: name.into(),
                exe: exe.into(),
                start_dir: start_dir.into(),
                launch_options: launch_options.into(),
                icon: icon.into(),
                hidden: false,
                app_id,
            },
            local::shortcuts::ShortcutOrigin::Plugin {
                source_plugin: plugin.into(),
                desktop_entry: String::new(),
            },
        )
    }

    #[test]
    fn w93_a2_plugin_shortcuts_merge_with_vdf_without_mutating_shortcuts_vdf() {
        const RAW_ACCT: u32 = 93_000_101;
        const VDF_APP_ID: u32 = 0x8d00_0001;
        const EMU_APP_ID: u32 = 0x8100_0010;
        const STORE_APP_ID: u32 = 0x8100_0020;

        let dir = tempfile::tempdir().unwrap();
        let vdf_path = dir
            .path()
            .join("userdata")
            .join(RAW_ACCT.to_string())
            .join("config")
            .join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_path.parent().unwrap()).unwrap();
        let original_vdf = sample_vdf(VDF_APP_ID, "User VDF Game", "/synthetic/vdf-game");
        std::fs::write(&vdf_path, &original_vdf).unwrap();
        let original_mtime = std::fs::metadata(&vdf_path).unwrap().modified().unwrap();

        let owner = model::account_to_steam_id(RAW_ACCT);
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: owner, account: "acct_w93".into() };
        state.apply(&login);
        let local = local::LocalState {
            steam_root: dir.path().to_path_buf(),
            ..Default::default()
        };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);

        let mut library = Library::default();
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login, &mut ctx);
            let discovered = library.steam_shortcuts(&ctx);
            assert_eq!(discovered.len(), 1);
            assert_eq!(library.import_shortcuts(vec![discovered[0].0.clone()]), 1);
        }

        // Apply live plugin snapshot including valid plugin rows, an unattributed row,
        // and a row colliding with the user's VDF app_id (user row must win).
        let mut snapshot = vec![
            plugin_row(
                EMU_APP_ID,
                "Zelda: BotW",
                "/usr/bin/eden",
                "/home/odin/roms",
                r#"MANGOHUD=1 %command% --rom "/sd/roms/zelda.nsp""#,
                "",
                "Armada Emulation",
            ),
            plugin_row(
                STORE_APP_ID,
                "Genshin Impact",
                "/home/odin/Armada/genshin.apk",
                "/home/odin/Armada",
                "ANDROID_SCALE=1 %command% --fullscreen",
                "",
                "Armada Store",
            ),
            (
                local::shortcuts::Shortcut {
                    name: "Unattributed Junk".into(),
                    exe: "/usr/bin/bad".into(),
                    app_id: 0x8100_0099,
                    ..Default::default()
                },
                local::shortcuts::ShortcutOrigin::Unattributed,
            ),
            plugin_row(
                VDF_APP_ID,
                "Colliding Plugin Name",
                "/usr/bin/collide",
                "",
                "",
                "",
                "Armada Store",
            ),
        ];
        // Duplicate app_id within snapshot should also be deduplicated cleanly.
        snapshot.push(plugin_row(
            EMU_APP_ID,
            "Zelda Duplicate",
            "/usr/bin/eden2",
            "",
            "",
            "",
            "Armada Emulation",
        ));
        library.apply_plugin_shortcuts_snapshot(owner, snapshot);

        assert_eq!(library.shortcut_count(), 3);
        assert_eq!(library.bp_shortcut_count_for(owner), Some(3));
        assert_eq!(library.bp_shortcut_count_for(owner + 1), None);

        {
            let ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let rows = library.shortcut_rows(&ctx);
            let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
            // Plugin rows appear first, then user VDF rows so Big Picture import receipts stay exact.
            assert_eq!(names, vec!["Zelda: BotW", "Genshin Impact", "User VDF Game"]);
        }

        // Search ranking across desktop plugin shortcuts works by name and ID.
        library.search = "zelda".into();
        let matched = library.matching_plugin_shortcuts();
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].1, "Zelda: BotW");
        library.search.clear();

        // Decky appStore metadata projection sees both user VDF and visible plugin shortcuts,
        // respecting hidden/private gates.
        let mut names_for_plugins: Vec<(AppId, String)> = library
            .imported_shortcut_names(owner)
            .map(|(id, n)| (id, n.to_owned()))
            .collect();
        names_for_plugins.sort_by_key(|(id, _)| *id);
        assert_eq!(
            names_for_plugins,
            vec![
                (EMU_APP_ID, "Zelda: BotW".into()),
                (STORE_APP_ID, "Genshin Impact".into()),
                (VDF_APP_ID, "User VDF Game".into()),
            ]
        );
        library.hidden.insert(STORE_APP_ID);
        assert!(!library.imported_shortcut_names(owner).any(|(id, _)| id == STORE_APP_ID));
        library.hidden.remove(&STORE_APP_ID);

        // Persisted Saved::custom NEVER captures ephemeral plugin shortcuts.
        let saved: Saved = serde_json::from_str(&library.save().unwrap()).unwrap();
        assert_eq!(saved.custom.len(), 1);
        assert_eq!(saved.custom[0].name, "User VDF Game");

        // Steam's shortcuts.vdf is strictly read-only (zero byte/mtime modification).
        assert_eq!(std::fs::read(&vdf_path).unwrap(), original_vdf);
        assert_eq!(std::fs::metadata(&vdf_path).unwrap().modified().unwrap(), original_mtime);
    }

    #[test]
    fn w93_a2_plugin_shortcut_launch_propagates_command_options_and_lepton_armada_compat_tool() {
        const OWNER: SteamId = 76561198000093002;
        const EMU_APP_ID: u32 = 0x8200_1001;
        const LEPTON_APP_ID: u32 = 0x8200_1002;
        const FALLBACK_OPT_ID: u32 = 0x8200_1003;

        // Numeric-ID global preferences are not shortcut authority.

        let mut library = Library::default();
        library.account = Some(OWNER);
        library.apply_plugin_shortcuts_snapshot(
            OWNER,
            vec![
                plugin_row(
                    EMU_APP_ID,
                    "Metroid Prime",
                    "/synthetic-nonexistent/eden",
                    "/synthetic-nonexistent/roms",
                    r#"MANGOHUD=1 %command% --rom "/sd/roms/prime.nsp""#,
                    "",
                    "Armada Emulation",
                ),
                plugin_row(
                    LEPTON_APP_ID,
                    "Honkai: Star Rail",
                    "/synthetic-nonexistent/armada/hsr.apk",
                    "/synthetic-nonexistent/armada",
                    "LEPTON_RES=1080p %command% --android",
                    "",
                    "Armada Store",
                ),
                plugin_row(
                    FALLBACK_OPT_ID,
                    "Fallback Opts App",
                    "/synthetic-nonexistent/armada/app.apk",
                    "",
                    "",
                    "",
                    "Armada Store",
                ),
            ],
        );
        // A conflicting store-game value must not fill an empty plugin option.
        library.set_game_launch_options(FALLBACK_OPT_ID, "ENV_A=1 %command% --from-game-settings".into());
        let key = library.resolve_shortcut_launch_by_app_id(LEPTON_APP_ID).unwrap().key;
        let expected = library.shortcut_property_draft(OWNER, key).unwrap();
        let mut values = expected.values.clone();
        values.pin = Some("lepton_armada".into());
        let active_catalog = non_steam_runtime_catalog_from(
            true,
            [("lepton_armada".into(), "Lepton Armada".into())],
        );
        let empty_catalog = non_steam_runtime_catalog_from(true, std::iter::empty());
        assert!(library.commit_shortcut_properties_in_catalog(&expected, values.clone(), Some(&empty_catalog)).is_err());
        library.commit_shortcut_properties_in_catalog(&expected, values, Some(&active_catalog)).unwrap();

        // 1. Verify %command% + compatTool ("lepton_armada") propagation into ResolvedShortcutLaunch.
        let emu = library.resolve_shortcut_launch_by_app_id(EMU_APP_ID).expect("emu shortcut resolved");
        assert!(emu.is_plugin);
        assert_eq!(emu.source_plugin.as_deref(), Some("Armada Emulation"));
        assert_eq!(emu.exe, "/synthetic-nonexistent/eden");
        assert_eq!(emu.start_dir, "/synthetic-nonexistent/roms");
        assert_eq!(emu.launch_options, r#"MANGOHUD=1 %command% --rom "/sd/roms/prime.nsp""#);
        assert_eq!(emu.steam_app_id, Some(EMU_APP_ID));
        assert_eq!(emu.compat_tool, None);
        assert_eq!(library.resolve_shortcut_launch_by_key(emu.key), Some(emu.clone()));

        let lepton = library.resolve_shortcut_launch_by_app_id(LEPTON_APP_ID).expect("lepton shortcut resolved");
        assert!(lepton.is_plugin);
        assert_eq!(lepton.source_plugin.as_deref(), Some("Armada Store"));
        assert_eq!(lepton.exe, "/synthetic-nonexistent/armada/hsr.apk");
        assert_eq!(lepton.launch_options, "LEPTON_RES=1080p %command% --android");
        assert_eq!(lepton.steam_app_id, Some(LEPTON_APP_ID));
        assert_eq!(lepton.compat_tool.as_deref(), Some("lepton_armada"));

        let fallback = library.resolve_shortcut_launch_by_app_id(FALLBACK_OPT_ID).expect("fallback shortcut resolved");
        assert_eq!(fallback.launch_options, "");
        assert_eq!(fallback.compat_tool, None);

        // 2. Verify RunGame entrypoint (`run_main_action`) routes plugin shortcuts through
        //    request_shortcut -> launch_shortcut -> spawn_non_steam (not Steam Command::Launch).
        let mut state = client::State::default();
        state.steam_id = OWNER;
        state.account = "acct_w93_launch".into();
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.run_main_action(&mut ctx, LEPTON_APP_ID);
        }
        // Must NOT emit a Steam Command::Launch, and must surface the formatted non-Steam launch error
        // for the synthetic nonexistent exe (proving launch_shortcut ran end-to-end).
        assert!(commands.try_recv().is_err());
        assert!(
            actions.iter().any(|a| matches!(a, extensions::Action::Toast(msg) if !msg.is_empty())),
            "expected shortcut launch toast from run_main_action, got {actions:?}"
        );

        // 3. Demo mode must refuse to launch plugin shortcuts via run_main_action.
        actions.clear();
        let mut demo_state = state.clone();
        demo_state.account = "demo".into();
        {
            let mut ctx = Ctx::new(&demo_state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.run_main_action(&mut ctx, LEPTON_APP_ID);
        }
        assert!(actions.is_empty());
        assert!(commands.try_recv().is_err());

        // Cleanup global compat pins.

    }

    #[test]
    fn w93_a2_plugin_shortcut_remove_disappears_live_and_isolates_accounts() {
        const ACCT_A: SteamId = 76561198000093101;
        const ACCT_B: SteamId = 76561198000093202;
        const EMU_A: u32 = 0x8300_0001;
        const STORE_B: u32 = 0x8300_0002;

        let dir = tempfile::tempdir().unwrap();
        let cover_img = dir.path().join("emu_cover.png");
        std::fs::write(&cover_img, b"\x89PNG\r\n\x1a\n").unwrap();
        let vdf_path = dir.path().join("shortcuts.vdf");
        let vdf_bytes = sample_vdf(0x8d00_9999, "User Manual", "/games/manual");
        std::fs::write(&vdf_path, &vdf_bytes).unwrap();

        let mut library = Library::default();
        let mut state_a = client::State::default();
        let login_a = client::Event::LoggedIn { steam_id: ACCT_A, account: "acct_a".into() };
        state_a.apply(&login_a);
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let egui = egui::Context::default();

        {
            let mut ctx = Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login_a, &mut ctx);
            library
                .save_shortcut(CustomGame {
                    name: "User Manual".into(),
                    exe: "/games/manual".into(),
                    ..Default::default()
                })
                .unwrap();
        }

        library.apply_plugin_shortcuts_snapshot(
            ACCT_A,
            vec![
                plugin_row(EMU_A, "Emu A", "/usr/bin/emu", "", "%command% --a", "", "Armada Emulation"),
                plugin_row(STORE_B, "Store B", "/usr/bin/store", "", "%command% --b", "", "Armada Store"),
            ],
        );
        let key_a = library.resolve_shortcut_launch_by_app_id(EMU_A).unwrap().key;
        let key_b = library.resolve_shortcut_launch_by_app_id(STORE_B).unwrap().key;
        library.plugin_selected = Some(key_a);
        library
            .set_shortcut_cover(key_a, Some(&cover_img.to_string_lossy()))
            .unwrap();
        assert_eq!(library.shortcut_count(), 3);

        // Simulate RemoveShortcut(EMU_A): snapshot now contains only STORE_B.
        library.apply_plugin_shortcuts_snapshot(
            ACCT_A,
            vec![plugin_row(STORE_B, "Store B", "/usr/bin/store", "", "%command% --b", "", "Armada Store")],
        );
        assert_eq!(library.shortcut_count(), 2);
        assert_eq!(library.bp_shortcut_count_for(ACCT_A), Some(2));
        assert!(library.plugin_selected.is_none(), "removed plugin shortcut must clear selection");
        assert!(library.resolve_shortcut_launch_by_app_id(EMU_A).is_none());
        assert!(library.resolve_shortcut_launch_by_key(key_a).is_none());
        assert!(library.launch_shortcut(key_a, &egui, None, None).is_err());
        assert!(library.resolve_shortcut_launch_by_app_id(STORE_B).is_some());
        assert!(!library.imported_shortcut_names(ACCT_A).any(|(id, _)| id == EMU_A));
        assert!(library.imported_shortcut_names(ACCT_A).any(|(id, _)| id == STORE_B));
        {
            let ctx = Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let names: Vec<String> = library.shortcut_rows(&ctx).into_iter().map(|r| r.name).collect();
            assert_eq!(names, vec!["Store B", "User Manual"]);
        }

        // Switching to Account B immediately clears Account A's plugin shortcuts.
        let mut state_b = client::State::default();
        let login_b = client::Event::LoggedIn { steam_id: ACCT_B, account: "acct_b".into() };
        state_b.apply(&login_b);
        {
            let mut ctx = Ctx::new(&state_b, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login_b, &mut ctx);
            assert_eq!(library.shortcut_count(), 0);
            assert!(library.shortcut_rows(&ctx).is_empty());
            assert!(library.resolve_shortcut_launch_by_app_id(STORE_B).is_none());
            assert!(library.launch_shortcut(key_b, &egui, None, None).is_err());
        }

        // VDF untouched.
        assert_eq!(std::fs::read(&vdf_path).unwrap(), vdf_bytes);
    }

    #[test]
    fn w93_a2_plugin_shortcut_file_stamp_detects_create_modify_and_delete() {
        const OWNER: SteamId = 76561198000093303;
        let dir = tempfile::tempdir().unwrap();
        let tag = local::shortcuts::plugin_shortcut_owner_tag(OWNER);
        let store_dir = dir.path().join("decky-shortcuts");
        let json_path = store_dir.join(format!("{tag}.json"));

        let s0 = PluginShortcutFileStamp::probe(dir.path(), OWNER);
        assert!(!s0.exists);

        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::write(&json_path, r#"{"format":1,"owner_tag":"x","records":[]}"#).unwrap();
        let s1 = PluginShortcutFileStamp::probe(dir.path(), OWNER);
        assert!(s1.exists);
        assert_ne!(s0, s1);

        std::fs::write(&json_path, r#"{"format":1,"owner_tag":"x","records":[{"appid":2147483649}]}"#).unwrap();
        let s2 = PluginShortcutFileStamp::probe(dir.path(), OWNER);
        assert!(s2.exists);
        assert_ne!(s1, s2);

        std::fs::remove_file(&json_path).unwrap();
        let s3 = PluginShortcutFileStamp::probe(dir.path(), OWNER);
        assert!(!s3.exists);
        assert_ne!(s2, s3);
    }

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    #[test]
    fn w93_a2_live_load_plugin_shortcuts_from_json_and_remove() {
        use std::os::unix::fs::PermissionsExt;

        const RAW_ACCT: u32 = 93_000_404;
        const EMU_APP_ID: u32 = 0x8400_0042;
        let owner = model::account_to_steam_id(RAW_ACCT);
        let tag = local::shortcuts::plugin_shortcut_owner_tag(owner);

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let store_dir = dir.path().join("decky-shortcuts");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let vdf_path = dir
            .path()
            .join("userdata")
            .join(RAW_ACCT.to_string())
            .join("config")
            .join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_path.parent().unwrap()).unwrap();
        let vdf_bytes = sample_vdf(0x8d00_0404, "Existing VDF", "/synthetic/vdf");
        std::fs::write(&vdf_path, &vdf_bytes).unwrap();

        let json_path = store_dir.join(format!("{tag}.json"));
        let write_store = |records: &str| {
            let tmp = store_dir.join(format!("{tag}.json.tmp"));
            let body = format!(r#"{{"format":1,"owner_tag":"{tag}","records":[{records}]}}"#);
            std::fs::write(&tmp, body).unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::rename(&tmp, &json_path).unwrap();
        };

        let launch_opts = if local::shortcuts::plugin_fields::strict_consent_enabled() {
            "--rom /sd/game.nsp"
        } else {
            "MANGOHUD=1 %command% --rom /sd/game.nsp"
        };
        write_store(&format!(
            r#"{{"appid":{EMU_APP_ID},"plugin":"Armada Emulation","source_plugin":"Armada Emulation","name":"Live JSON Emu","exe":"/usr/bin/eden","start_dir":"/home/odin/roms","launch_options":"{launch_opts}","icon":"","desktop_entry":""}}"#
        ));

        let mut library = Library::default();
        library.set_plugin_shortcuts_config_root(dir.path().to_path_buf());
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: owner, account: "acct_linux".into() };
        state.apply(&login);
        let local = local::LocalState {
            steam_root: dir.path().to_path_buf(),
            ..Default::default()
        };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);

        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login, &mut ctx);
            assert_eq!(library.shortcut_count(), 1);
            let rows = library.shortcut_rows(&ctx);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].name, "Live JSON Emu");
            let resolved = library.resolve_shortcut_launch_by_app_id(EMU_APP_ID).unwrap();
            assert_eq!(resolved.launch_options, launch_opts);
        }

        // Simulate RemoveShortcut rewriting JSON without the entry; forced refresh drops it immediately.
        write_store("");
        {
            let ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.sync_plugin_shortcuts_for_ctx(&ctx, true);
            assert_eq!(library.shortcut_count(), 0);
            assert!(library.shortcut_rows(&ctx).is_empty());
            assert!(library.resolve_shortcut_launch_by_app_id(EMU_APP_ID).is_none());
        }

        assert_eq!(std::fs::read(&vdf_path).unwrap(), vdf_bytes);
    }
}

#[cfg(test)]
mod w95_a2_plugin_shortcut_hardening_tests {
    use super::*;

    fn sample_vdf(app_id: u32, name: &str, exe: &str) -> Vec<u8> {
        let mut bytes = b"\x00shortcuts\x00\x000\x00\x02appid\x00".to_vec();
        bytes.extend_from_slice(&app_id.to_le_bytes());
        for (k, v) in [
            ("AppName", name),
            ("Exe", exe),
            ("StartDir", "/synthetic-vdf"),
            ("LaunchOptions", "--from-vdf"),
        ] {
            bytes.push(0x01);
            bytes.extend_from_slice(k.as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(v.as_bytes());
            bytes.push(0);
        }
        bytes.extend_from_slice(&[0x08, 0x08, 0x08]);
        bytes
    }

    fn plugin_row(
        app_id: u32,
        name: &str,
        exe: &str,
        start_dir: &str,
        launch_options: &str,
        icon: &str,
        plugin: &str,
    ) -> (local::shortcuts::Shortcut, local::shortcuts::ShortcutOrigin) {
        (
            local::shortcuts::Shortcut {
                name: name.into(),
                exe: exe.into(),
                start_dir: start_dir.into(),
                launch_options: launch_options.into(),
                icon: icon.into(),
                hidden: false,
                app_id,
            },
            local::shortcuts::ShortcutOrigin::Plugin {
                source_plugin: plugin.into(),
                desktop_entry: String::new(),
            },
        )
    }

    #[test]
    fn w95_a2_melonds_and_android_apk_add_update_remove_reloads_live_without_mutating_vdf() {
        const RAW_ACCT: u32 = 95_000_101;
        const VDF_APP_ID: u32 = 0x8f00_0001;
        const MELONDS_ID: u32 = 0x8f00_0010;
        const ANDROID_APK_ID: u32 = 0x8f00_0020;

        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("userdata").join(RAW_ACCT.to_string()).join("config");
        let grid_dir = cfg_dir.join("grid");
        std::fs::create_dir_all(&grid_dir).unwrap();
        let vdf_path = cfg_dir.join("shortcuts.vdf");
        let original_vdf = sample_vdf(VDF_APP_ID, "User VDF Game", "/synthetic/vdf-game");
        std::fs::write(&vdf_path, &original_vdf).unwrap();
        let original_mtime = std::fs::metadata(&vdf_path).unwrap().modified().unwrap();

        let melonds_icon = dir.path().join("melonDS_icon.png");
        let apk_grid_art = grid_dir.join(format!("{ANDROID_APK_ID}p.png"));
        std::fs::write(&melonds_icon, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&apk_grid_art, b"\x89PNG\r\n\x1a\n").unwrap();

        client::set_app_proton(MELONDS_ID, None);
        client::set_app_proton(ANDROID_APK_ID, Some("lepton_armada".into()));

        let owner = model::account_to_steam_id(RAW_ACCT);
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: owner, account: "acct_w95_live".into() };
        state.apply(&login);
        let local = local::LocalState {
            steam_root: dir.path().to_path_buf(),
            ..Default::default()
        };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);

        let mut library = Library::default();
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login, &mut ctx);
        }
        // Drain initial LoggedIn commands (LoadSteamCollections / LoadPlayerGames)
        // so the RunGame assertion below verifies zero Steam Command::Launch emissions.
        while commands.try_recv().is_ok() {}

        // 1. Add melonDS (Armada Emulation) + Android .apk (Armada Store, compat_tool = lepton_armada).
        library.apply_plugin_shortcuts_snapshot(
            owner,
            vec![
                plugin_row(
                    MELONDS_ID,
                    "melonDS",
                    "/synthetic-nonexistent/Applications/melonDS (ARM64).AppImage",
                    "/synthetic-nonexistent/Applications",
                    r#"MANGOHUD=1 %command% "/sd/roms/nds/Mario Kart DS (USA).nds""#,
                    &melonds_icon.to_string_lossy(),
                    "Armada Emulation",
                ),
                plugin_row(
                    ANDROID_APK_ID,
                    "agy-test-android-v1",
                    "/synthetic-nonexistent/armada/com.example.agy_test/app-v1.apk",
                    "/synthetic-nonexistent/armada/com.example.agy_test",
                    "LEPTON_RES=1080p %command% --android",
                    "",
                    "Armada Store",
                ),
            ],
        );

        let melonds_key_v1 = library.resolve_shortcut_launch_by_app_id(MELONDS_ID).unwrap().key;
        let apk_key_v1 = library.resolve_shortcut_launch_by_app_id(ANDROID_APK_ID).unwrap().key;
        library.plugin_selected = Some(apk_key_v1);

        {
            let ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let rows = library.shortcut_rows(&ctx);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].name, "melonDS");
            assert!(rows[0].custom_cover.as_deref().is_some_and(|u| u.ends_with("melonDS_icon.png")));
            assert_eq!(rows[1].name, "agy-test-android-v1");
            // Empty `icon` falls back cleanly to Steam's `userdata/<acct>/config/grid/<appid>p.png`.
            assert!(
                rows[1]
                    .custom_cover
                    .as_deref()
                    .is_some_and(|u| u.ends_with(&format!("{ANDROID_APK_ID}p.png"))),
                "expected Steam grid portrait fallback, got {:?}",
                rows[1].custom_cover
            );
        }

        // 2. Update both shortcuts in place (e.g. melonDS args changed, APK replaced v1 -> v2):
        //    keys and `plugin_selected` stay stable across live reload without restarting Aurora!
        library.apply_plugin_shortcuts_snapshot(
            owner,
            vec![
                plugin_row(
                    MELONDS_ID,
                    "melonDS",
                    "/synthetic-nonexistent/Applications/melonDS (ARM64).AppImage",
                    "/synthetic-nonexistent/Applications",
                    r#"MANGOHUD=1 %command% "/sd/roms/nds/Pokemon Platinum (USA).nds""#,
                    &melonds_icon.to_string_lossy(),
                    "Armada Emulation",
                ),
                plugin_row(
                    ANDROID_APK_ID,
                    "agy-test-android-v2",
                    "/synthetic-nonexistent/armada/com.example.agy_test/app-v2.apk",
                    "/synthetic-nonexistent/armada/com.example.agy_test",
                    "LEPTON_RES=1440p %command% --android --v2",
                    "",
                    "Armada Store",
                ),
            ],
        );

        let melonds_v2 = library.resolve_shortcut_launch_by_app_id(MELONDS_ID).unwrap();
        let apk_v2 = library.resolve_shortcut_launch_by_app_id(ANDROID_APK_ID).unwrap();
        assert_eq!(melonds_v2.key, melonds_key_v1, "update must keep stable key");
        assert_eq!(apk_v2.key, apk_key_v1, "update must keep stable key");
        assert_eq!(library.plugin_selected, Some(apk_key_v1), "selection must survive live update");
        assert_eq!(
            melonds_v2.launch_options,
            r#"MANGOHUD=1 %command% "/sd/roms/nds/Pokemon Platinum (USA).nds""#
        );
        assert_eq!(apk_v2.exe, "/synthetic-nonexistent/armada/com.example.agy_test/app-v2.apk");
        assert_eq!(apk_v2.launch_options, "LEPTON_RES=1440p %command% --android --v2");
        assert_eq!(apk_v2.compat_tool, None, "a changed publisher source needs fresh approval");

        // RunGame routes updated Android .apk shortcut through launch_shortcut (never Steam Command::Launch).
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.run_main_action(&mut ctx, ANDROID_APK_ID);
        }
        assert!(commands.try_recv().is_err());
        assert!(actions.iter().any(|a| matches!(a, extensions::Action::Toast(msg) if !msg.is_empty())));

        // 3. Remove Android .apk shortcut live: disappears cleanly, clears selection, preserves melonDS.
        library.apply_plugin_shortcuts_snapshot(
            owner,
            vec![plugin_row(
                MELONDS_ID,
                "melonDS",
                "/synthetic-nonexistent/Applications/melonDS (ARM64).AppImage",
                "/synthetic-nonexistent/Applications",
                r#"MANGOHUD=1 %command% "/sd/roms/nds/Pokemon Platinum (USA).nds""#,
                &melonds_icon.to_string_lossy(),
                "Armada Emulation",
            )],
        );
        assert_eq!(library.shortcut_count(), 1);
        assert!(library.plugin_selected.is_none());
        assert!(library.resolve_shortcut_launch_by_app_id(ANDROID_APK_ID).is_none());
        assert!(library.resolve_shortcut_launch_by_app_id(MELONDS_ID).is_some());

        // RunGame after RemoveShortcut fails closed: emits no Steam launch and no stale shortcut launch.
        actions.clear();
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.run_main_action(&mut ctx, ANDROID_APK_ID);
        }
        assert!(commands.try_recv().is_err());
        assert!(actions.is_empty());

        // Steam's shortcuts.vdf remains completely untouched.
        assert_eq!(std::fs::read(&vdf_path).unwrap(), original_vdf);
        assert_eq!(std::fs::metadata(&vdf_path).unwrap().modified().unwrap(), original_mtime);

        client::set_app_proton(ANDROID_APK_ID, None);
    }

    #[test]
    fn w95_a2_unimported_vdf_appid_collision_suppresses_plugin_deterministically_and_guards_empty_exe() {
        const RAW_ACCT: u32 = 95_000_202;
        const VDF_APP_ID: u32 = 0x8f00_0201;
        const PLUGIN_OK_ID: u32 = 0x8f00_0202;

        let dir = tempfile::tempdir().unwrap();
        let vdf_path = dir
            .path()
            .join("userdata")
            .join(RAW_ACCT.to_string())
            .join("config")
            .join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_path.parent().unwrap()).unwrap();
        let original_vdf = sample_vdf(VDF_APP_ID, "Unimported Steam Shortcut", "/synthetic/vdf-only");
        std::fs::write(&vdf_path, &original_vdf).unwrap();

        let owner = model::account_to_steam_id(RAW_ACCT);
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: owner, account: "acct_w95_collide".into() };
        state.apply(&login);
        let local = local::LocalState {
            steam_root: dir.path().to_path_buf(),
            ..Default::default()
        };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);

        let mut library = Library::default();
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login, &mut ctx);
        }

        // Notice VDF_APP_ID is NOT imported into `library.custom`, yet it exists in `shortcuts.vdf`.
        // A plugin shortcut colliding with VDF_APP_ID must STILL yield deterministically to VDF.
        library.apply_plugin_shortcuts_snapshot(
            owner,
            vec![
                plugin_row(
                    VDF_APP_ID,
                    "Hijack Attempt",
                    "/synthetic/hijack.apk",
                    "",
                    "",
                    "",
                    "Armada Store",
                ),
                plugin_row(
                    PLUGIN_OK_ID,
                    "Legit Android App",
                    "/synthetic/legit.apk",
                    "/synthetic",
                    "%command% --android",
                    "",
                    "Armada Store",
                ),
            ],
        );

        assert_eq!(library.shortcut_count(), 1);
        assert!(library.resolve_shortcut_launch_by_app_id(VDF_APP_ID).is_none());
        assert_eq!(
            library.resolve_shortcut_launch_by_app_id(PLUGIN_OK_ID).unwrap().exe,
            "/synthetic/legit.apk"
        );

        // Guard against empty-exe imports and single-quoted manual path normalization.
        assert_eq!(
            library.import_shortcuts(vec![local::shortcuts::Shortcut {
                name: "Blank Exe".into(),
                exe: "   ".into(),
                ..Default::default()
            }]),
            0
        );
        let idx = library
            .save_shortcut(CustomGame {
                name: "Single Quoted APK".into(),
                exe: "'/home/armada/My Apps/demo.apk'".into(),
                start_dir: "'/home/armada/My Apps'".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(library.custom[idx].exe, "/home/armada/My Apps/demo.apk");
        assert_eq!(library.custom[idx].start_dir, "/home/armada/My Apps");
        assert!(library
            .save_shortcut(CustomGame {
                name: "Quoted Empty".into(),
                exe: "''".into(),
                ..Default::default()
            })
            .is_err());

        assert_eq!(std::fs::read(&vdf_path).unwrap(), original_vdf);
    }

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    #[test]
    fn w95_a2_malformed_owner_json_fails_closed_without_dropping_user_shortcuts_and_recovers_live() {
        use std::os::unix::fs::PermissionsExt;

        const RAW_ACCT: u32 = 95_000_303;
        const MELONDS_ID: u32 = 0x8f00_0301;
        let owner = model::account_to_steam_id(RAW_ACCT);
        let tag = local::shortcuts::plugin_shortcut_owner_tag(owner);

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let store_dir = dir.path().join("decky-shortcuts");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let vdf_path = dir
            .path()
            .join("userdata")
            .join(RAW_ACCT.to_string())
            .join("config")
            .join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_path.parent().unwrap()).unwrap();
        let vdf_bytes = sample_vdf(0x8d00_0303, "Existing User VDF", "/synthetic/user-vdf");
        std::fs::write(&vdf_path, &vdf_bytes).unwrap();

        let json_path = store_dir.join(format!("{tag}.json"));
        let write_raw = |body: &str| {
            let tmp = store_dir.join(format!("{tag}.json.tmp"));
            std::fs::write(&tmp, body).unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::rename(&tmp, &json_path).unwrap();
        };

        // Start with malformed JSON in owner's decky-shortcuts file.
        write_raw("{corrupt json");

        let mut library = Library::default();
        library.set_plugin_shortcuts_config_root(dir.path().to_path_buf());
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: owner, account: "acct_w95_malformed".into() };
        state.apply(&login);
        let local = local::LocalState {
            steam_root: dir.path().to_path_buf(),
            ..Default::default()
        };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);

        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.on_event(&login, &mut ctx);
            let discovered = library.steam_shortcuts(&ctx);
            assert_eq!(library.import_shortcuts(vec![discovered[0].0.clone()]), 1);
            // Malformed plugin JSON failed closed while user's VDF shortcut remains intact.
            assert_eq!(library.shortcut_count(), 1);
            let rows = library.shortcut_rows(&ctx);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].name, "Existing User VDF");
        }

        // Repair the owner JSON with a valid melonDS shortcut and open via NavigateApp arg:
        // Library::on_navigate immediately force-reloads and selects it without restarting Aurora!
        write_raw(&format!(
            r#"{{"format":1,"owner_tag":"{tag}","records":[{{"appid":{MELONDS_ID},"plugin":"Armada Emulation","source_plugin":"Armada Emulation","name":"melonDS","exe":"/home/armada/Applications/melonDS.AppImage","start_dir":"/home/armada/Applications","launch_options":"--fullscreen","icon":"","desktop_entry":""}}]}}"#
        ));
        library.on_navigate("library", Some(&MELONDS_ID.to_string()));
        assert!(library.plugin_selected.is_some());
        assert_eq!(library.shortcut_count(), 2);

        // Corrupting the file again drops only the plugin shortcut, keeping the user VDF shortcut intact.
        write_raw(r#"{"format":999,"owner_tag":"wrong","records":[]}"#);
        {
            let ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            library.sync_plugin_shortcuts_for_ctx(&ctx, true);
            assert_eq!(library.shortcut_count(), 1);
            assert!(library.plugin_selected.is_none());
            assert_eq!(library.shortcut_rows(&ctx)[0].name, "Existing User VDF");
        }

        assert_eq!(std::fs::read(&vdf_path).unwrap(), vdf_bytes);
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod w121_verify_ui_receipt_tests {
    use super::*;
    use local::odin_verify::Outcome;

    #[test]
    fn w121_verify_ui_rejects_stale_empty_and_incomplete_reports() {
        let mut report = VerifyReport::default();
        assert_eq!(Library::odin_verify_ui_outcome(&report, true), Outcome::Incomplete);
        report.files = 3;
        report.ok = 3;
        assert_eq!(Library::odin_verify_ui_outcome(&report, true), Outcome::Passed);
        assert_eq!(Library::odin_verify_ui_outcome(&report, false), Outcome::Incomplete);
        report.unchecked_depots.push(42);
        assert_eq!(Library::odin_verify_ui_outcome(&report, true), Outcome::Incomplete);
        report.unchecked_depots.clear();
        report.ok -= 1;
        report.missing.push("synthetic".into());
        assert_eq!(Library::odin_verify_ui_outcome(&report, true), Outcome::NeedsReview(1));
        assert_eq!(Library::odin_verify_ui_outcome(&report, false), Outcome::Incomplete);
        report.cancelled = true;
        assert_eq!(Library::odin_verify_ui_outcome(&report, false), Outcome::Cancelled);
    }
}

#[cfg(test)]
mod w14_dlc_transaction_tests {
    use super::*;
    #[test]
    fn shortcut_sensitive_input_is_never_a_log_field(){
        let fake_url="https://example.invalid/private-token-xyz";
        let fake_path="/home/fixture/private-token-xyz/file";
        assert_eq!(shortcut_redaction_category(fake_url),"url");
        assert_eq!(shortcut_redaction_category(fake_path),"path");
        assert!(!format_shortcut_error(fake_url).contains("private-token-xyz"));
        assert!(!format_shortcut_error(fake_path).contains("private-token-xyz"));
    }
    #[test]
    fn draft_never_mutates_saved_preferences_and_cross_scope_rejected(){
        let mut snapshot=GameManageSnapshot::default();
        snapshot.enabled_dlc.insert(7);
        let scope=DlcDraftScope{owner:10,epoch:1,app:42,visit:5,native:true,source:None};
        let mut draft=DlcDraft{scope:scope.clone(),last_frame:10,baseline_enabled:snapshot.enabled_dlc.clone(),
            baseline_disabled:snapshot.disabled_dlc.clone(),enabled:snapshot.enabled_dlc.clone(),disabled:snapshot.disabled_dlc.clone(),
            branch:String::new(),language:String::new()};
        draft.set(7,false);
        assert!(snapshot.enabled_dlc.contains(&7));assert!(snapshot.disabled_dlc.is_empty());
        assert!(draft.disabled.contains(&7));assert!(draft.matches(&scope,&snapshot,11));
        assert!(!draft.matches(&DlcDraftScope{visit:6,..scope.clone()},&snapshot,11));
        assert!(!draft.matches(&DlcDraftScope{owner:11,..scope.clone()},&snapshot,11));
        assert!(!draft.matches(&DlcDraftScope{epoch:2,..scope.clone()},&snapshot,11));
        assert!(!draft.matches(&scope,&snapshot,12));
        snapshot.disabled_dlc.insert(8);
        assert!(!draft.current_preferences(&snapshot));
    }

    fn w35_depot(id:u32, dlc:Option<AppId>, branch:&str, gid:u64, os:&str) -> model::DepotInfo {
        model::DepotInfo { id, dlc_app:dlc, os:os.into(),
            manifests:vec![(branch.into(),gid,1024)], ..Default::default() }
    }

    fn w35_dlc(id:AppId) -> model::OwnedApp {
        model::OwnedApp { app_id:id, kind:"dlc".into(), parent:Some(100), ..Default::default() }
    }

    fn w35_draft() -> DlcDraft {
        DlcDraft {
            scope:DlcDraftScope { owner:10, epoch:20, app:100, visit:30, native:true,
                source:Some((PathBuf::from("/fixture/library"),PathBuf::from("/fixture/game"),456,Some(1))) },
            last_frame:1, baseline_enabled:BTreeSet::new(), baseline_disabled:BTreeSet::new(),
            enabled:BTreeSet::new(), disabled:BTreeSet::new(), branch:"beta".into(), language:String::new(),
        }
    }

    fn w35_request(draft:&DlcDraft) -> client::download::InstallRequest {
        client::download::InstallRequest {
            app_id:100, library:PathBuf::from("/fixture/library"),steam_root:PathBuf::from("/fixture/library"),
            branch:draft.branch.clone(),language:"english".into(),platform:"linux".into(),
            skip_dlc:draft.disabled.iter().copied().collect(),add_dlc:draft.enabled.iter().copied().collect(),
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            target:None,
        }
    }

    #[test]
    fn w35_dlc_rejects_entire_mixed_platform_or_branch_review() {
        let mut app=model::OwnedApp { app_id:100, depots:vec![
            w35_depot(1,None,"beta",11,"linux"),
            w35_depot(2,Some(201),"beta",22,"linux"),
            w35_depot(3,Some(202),"beta",33,"windows"),
        ], ..Default::default() };
        let (a,b)=(w35_dlc(201),w35_dlc(202));
        let owned=HashSet::from([100,201,202]);
        let lookup=|id| match id {201=>Some(&a),202=>Some(&b),_=>None};
        let base=[(1,11,1024,None)];
        let target_a=[base[0],(2,22,1024,Some(201))];
        let mut draft=w35_draft();
        draft.set(201,true);
        assert!(verify_dlc_choices(&app,&owned,lookup,&draft,&w35_request(&draft),&base,&target_a)
            .unwrap().get(&201).unwrap().file_change);
        draft.set(202,true);
        assert!(matches!(verify_dlc_choices(&app,&owned,lookup,&draft,&w35_request(&draft),&base,&target_a),
            Err(DlcReviewError::Ineligible(202))));
        assert_eq!(draft.enabled,BTreeSet::from([201,202]));
        draft.enabled.remove(&201);
        assert!(matches!(verify_dlc_choices(&app,&owned,lookup,&draft,&w35_request(&draft),&base,&base),
            Err(DlcReviewError::Ineligible(202))));
        // A public fallback, even if returned by an upstream picker, is not
        // proof of the explicitly selected branch.
        app.depots[2]=w35_depot(3,Some(202),"public",33,"linux");
        let alleged_target=[base[0],(3,33,1024,Some(202))];
        assert!(matches!(verify_dlc_choices(&app,&owned,lookup,&draft,&w35_request(&draft),&base,&alleged_target),
            Err(DlcReviewError::Ineligible(202))));
    }

    #[test]
    fn w35_dlc_verified_no_file_choices_and_shared_identity() {
        let mut shared=w35_depot(2,None,"beta",22,"linux");
        shared.shared_install=true;
        let (a,mut b,c)=(w35_dlc(201),w35_dlc(202),w35_dlc(203));
        b.depots.push(shared);
        let app=model::OwnedApp {app_id:100,depots:vec![
            w35_depot(1,None,"beta",11,"linux"),
            w35_depot(2,None,"beta",22,"linux"),
            w35_depot(3,Some(203),"beta",33,"linux"),
        ],..Default::default()};
        let lookup=|id| match id {201=>Some(&a),202=>Some(&b),203=>Some(&c),_=>None};
        let owned=HashSet::from([100,201,202,203]);
        let installed=[(1,11,1024,None),(2,22,1024,None),(3,33,1024,Some(203))];
        let mut draft=w35_draft();
        draft.set(201,false);
        draft.set(202,true);
        draft.set(203,true);
        let choices=verify_dlc_choices(&app,&owned,lookup,&draft,&w35_request(&draft),&installed,&installed).unwrap();
        assert_eq!(choices[&201].source,DlcChoiceSource::EntitlementOnly);
        assert!(matches!(&choices[&202].source,DlcChoiceSource::Shared(rows) if rows==&vec![installed[1]]));
        assert!(matches!(&choices[&203].source,DlcChoiceSource::Target(rows) if rows==&vec![installed[2]]));
        assert!(choices.values().all(|change| !change.file_change));
        let lost_shared=[installed[0],installed[2]];
        assert!(matches!(verify_dlc_choices(&app,&owned,lookup,&draft,&w35_request(&draft),&lost_shared,&lost_shared),
            Err(DlcReviewError::Ineligible(202))));
        let borrowed=HashSet::from([100,202,203]);
        assert!(matches!(verify_dlc_choices(&app,&borrowed,lookup,&draft,&w35_request(&draft),&installed,&installed),
            Err(DlcReviewError::Ineligible(201))));
        draft.set(203,false);
        let target=[installed[0],installed[1]];
        let choices=verify_dlc_choices(&app,&owned,lookup,&draft,&w35_request(&draft),&installed,&target).unwrap();
        assert!(matches!(&choices[&203].source,DlcChoiceSource::Installed(rows) if rows==&vec![installed[2]]));
        assert!(choices[&203].file_change);
    }

    #[test]
    fn w35_dlc_freeze_rechecks_identity_and_saves_only_fully_reviewed_delta() {
        let mut draft=w35_draft();
        draft.baseline_enabled.insert(300);
        draft.enabled.insert(300);
        draft.set(201,true);
        let row=(1,11,1024,None);
        let frozen=FrozenDlcReview { request:w35_request(&draft),draft,
            installed_build:(51,"beta".into()),installed_language:Some("english".into()),
            installed_depots:vec![row],target_depots:vec![row],release:(51,90),
            choices:BTreeMap::from([(201,VerifiedDlcChoice { enable:true,source:DlcChoiceSource::EntitlementOnly,file_change:false })]),
        };
        let mut lib=Library::default();
        lib.games.insert(100,GameSettings { enabled_dlc:BTreeSet::from([300]),branch:"beta".into(),..Default::default() });
        let mut stale=frozen.clone();
        stale.draft.scope.source.as_mut().unwrap().1=PathBuf::from("/fixture/replacement");
        assert!(!frozen.same_as(&stale));
        stale=frozen.clone();
        stale.choices.get_mut(&201).unwrap().source=DlcChoiceSource::Target(vec![(2,22,1024,Some(201))]);
        assert!(!frozen.same_as(&stale));
        stale=frozen.clone();
        stale.draft.set(202,true);
        assert!(!lib.save_verified_dlc_preferences(&stale));
        assert_eq!(lib.game_manage_snapshot(100).enabled_dlc,BTreeSet::from([300]));
        assert!(lib.save_verified_dlc_preferences(&frozen));
        assert_eq!(lib.game_manage_snapshot(100).enabled_dlc,BTreeSet::from([201,300]));
        assert!(!lib.save_verified_dlc_preferences(&frozen),"late/replayed review fails the saved-preference CAS");
    }

}

#[cfg(test)]
mod m29l_library_facets_tests {
    use super::*;

    #[test]
    fn m29l_bp_collection_snapshot_5000_games_50_collections_hot_scroll_and_invalidation() {
        let owner = model::account_to_steam_id(92_000_053);
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: owner, account: "m29l_hot".into() };
        state.apply(&login);
        state.apply(&client::Event::LaunchEpoch { owner, epoch: 7 });
        state.apply(&client::Event::Link(client::Link::Online));
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);

        let mut lib = Library::default();
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&login, &mut ctx);
        }

        // Seed 5,000 games across 50 confirmed Steam collections (100 games each),
        // plus 200 favorites and 50 hidden games.
        let mut remote_list: Vec<model::SteamCollection> = Vec::with_capacity(52);
        remote_list.push(model::SteamCollection {
            id: "favorite".into(),
            name: String::new(),
            games: (1..=200).collect(),
            dynamic: false,
        });
        remote_list.push(model::SteamCollection {
            id: "hidden".into(),
            name: String::new(),
            games: (501..=550).collect(),
            dynamic: false,
        });
        for c in 0..50_u32 {
            let start = c * 100 + 1;
            remote_list.push(model::SteamCollection {
                id: format!("uc-m29l-{c:02}"),
                name: format!("Collection {c:02}"),
                games: (start..start + 100).collect(),
                dynamic: false,
            });
        }
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&client::Event::SteamCollections(Ok(remote_list)), &mut ctx);
        }

        // Cold build creates exactly 1 snapshot covering all 50 confirmed collections, favorites, and hidden.
        let cold = lib.bp_collection_snapshot(&state, false, true);
        assert_eq!(lib.bp_collection_snapshot_builds(), 1);
        assert_eq!(cold.favorites.len(), 200);
        assert_eq!(cold.hidden.len(), 50);
        assert_eq!(cold.collections.len(), 50);
        assert_eq!(cold.collections[0].2.len(), 100);

        // 200 consecutive hot scroll frames reuse the identical Arc without cloning or sorting.
        for _ in 0..200 {
            let warm = lib.bp_collection_snapshot(&state, false, true);
            assert!(Arc::ptr_eq(&warm, &cold));
            assert_eq!(warm.generation, cold.generation);
        }
        assert_eq!(lib.bp_collection_snapshot_builds(), 1);

        // Same-length favorite content swap (remove 1, add 5001) immediately invalidates.
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(!lib.toggle_favorite(&mut ctx, 1));
            assert!(lib.toggle_favorite(&mut ctx, 5001));
        }
        let after_fav = lib.bp_collection_snapshot(&state, false, true);
        assert_eq!(lib.bp_collection_snapshot_builds(), 2);
        assert_ne!(after_fav.generation, cold.generation);
        assert_eq!(after_fav.favorites.len(), 200);
        assert!(!after_fav.favorites.contains(&1));
        assert!(after_fav.favorites.contains(&5001));

        // Same-length hidden content swap (remove 501, add 5002) immediately invalidates.
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(!lib.toggle_hidden(&mut ctx, 501));
            assert!(lib.toggle_hidden(&mut ctx, 5002));
        }
        let after_hidden = lib.bp_collection_snapshot(&state, false, true);
        assert_eq!(lib.bp_collection_snapshot_builds(), 3);
        assert_eq!(after_hidden.hidden.len(), 50);
        assert!(!after_hidden.hidden.contains(&501));
        assert!(after_hidden.hidden.contains(&5002));

        // Confirmed remote same-length member swap via SteamCollectionsSaved immediately invalidates.
        lib.collections_saving = true;
        let swapped_games: BTreeSet<AppId> = (2..=100).chain(std::iter::once(5099)).collect();
        assert_eq!(swapped_games.len(), 100);
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(
                &client::Event::SteamCollectionsSaved {
                    save: vec![(
                        "uc-m29l-00".into(),
                        client::collections::Entry {
                            name: "Collection 00".into(),
                            games: swapped_games.clone(),
                        },
                    )],
                    delete: Vec::new(),
                    result: Ok(()),
                },
                &mut ctx,
            );
        }
        let after_saved = lib.bp_collection_snapshot(&state, false, true);
        assert_eq!(lib.bp_collection_snapshot_builds(), 4);
        assert_eq!(after_saved.collections[0].0, "uc-m29l-00");
        assert_eq!(after_saved.collections[0].2, swapped_games);

        // Dynamic collection updates invalidate immediately on ARM64.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let before_dyn = lib.bp_collection_snapshot_builds();
            let dyn_one = vec![model::SteamCollection {
                id: "uc-dyn-1".into(),
                name: "Dynamic Rule".into(),
                games: vec![10, 20],
                dynamic: true,
            }];
            {
                let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                lib.on_event(&client::Event::SteamCollections(Ok(dyn_one)), &mut ctx);
            }
            let snap_dyn_1 = lib.bp_collection_snapshot(&state, false, true);
            assert_eq!(lib.bp_collection_snapshot_builds(), before_dyn + 1);
            assert!(snap_dyn_1.dynamic.iter().any(|(acct, dc)| *acct && dc.id == "uc-dyn-1" && dc.games == vec![10, 20]));

            // Same-length dynamic membership swap invalidates immediately.
            let dyn_two = vec![model::SteamCollection {
                id: "uc-dyn-1".into(),
                name: "Dynamic Rule".into(),
                games: vec![10, 30],
                dynamic: true,
            }];
            {
                let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                lib.on_event(&client::Event::SteamCollections(Ok(dyn_two)), &mut ctx);
            }
            let snap_dyn_2 = lib.bp_collection_snapshot(&state, false, true);
            assert_eq!(lib.bp_collection_snapshot_builds(), before_dyn + 2);
            assert!(snap_dyn_2.dynamic.iter().any(|(acct, dc)| *acct && dc.id == "uc-dyn-1" && dc.games == vec![10, 30]));
        }

        // Offline retirement drops confirmed remote collections immediately on the next snapshot.
        let before_offline = lib.bp_collection_snapshot_builds();
        let offline = client::Event::Link(client::Link::Offline);
        state.apply(&offline);
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&offline, &mut ctx);
        }
        let after_offline = lib.bp_collection_snapshot(&state, false, true);
        assert_eq!(lib.bp_collection_snapshot_builds(), before_offline + 1);
        assert!(after_offline.collections.is_empty(), "confirmed remote collections must retire offline");
        // Stable offline scroll still reuses the retired snapshot without rebuilding.
        let warm_offline = lib.bp_collection_snapshot(&state, false, true);
        assert!(Arc::ptr_eq(&warm_offline, &after_offline));
        assert_eq!(lib.bp_collection_snapshot_builds(), before_offline + 1);

        // Logout retirement also invalidates immediately.
        let logout = client::Event::LoggedOut { reason: "fixture".into() };
        state.apply(&logout);
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&logout, &mut ctx);
        }
        let after_logout = lib.bp_collection_snapshot(&state, false, false);
        assert_eq!(lib.bp_collection_snapshot_builds(), before_offline + 2);
        assert!(after_logout.collections.is_empty());
    }

    #[test]
    fn m29l_shortcut_runtime_catalog_commit_broken_pin_active_catalog_and_decky_readonly() {
        let owner = model::account_to_steam_id(92_000_077);
        let mut lib = Library { account: Some(owner), ..Default::default() };

        // Catalog builder filters malformed slash/control tool names and deduplicates.
        let catalog_v1 = non_steam_runtime_catalog_from(
            true,
            [
                ("GE-Proton9-1".to_owned(), "GE-Proton 9-1".to_owned()),
                ("GE-Proton9-1".to_owned(), "Duplicate".to_owned()),
                ("../escape".to_owned(), "Bad".to_owned()),
                ("bad\nline".to_owned(), "Bad2".to_owned()),
                ("Proton-Old-7.0".to_owned(), "Proton Old 7.0".to_owned()),
            ],
        );
        assert!(catalog_v1.iter().any(|(p, _)| p.is_none()));
        assert!(catalog_v1.iter().any(|(p, _)| p.as_deref() == Some("GE-Proton9-1")));
        assert!(catalog_v1.iter().any(|(p, _)| p.as_deref() == Some("Proton-Old-7.0")));
        assert!(!catalog_v1.iter().any(|(p, _)| p.as_deref() == Some("../escape")));
        assert_eq!(non_steam_runtime_catalog_from(false, [("GE-Proton9-1".into(), "GE".into())]).len(), 1);

        // Discovery refreshes: Proton-Old-7.0 is removed, GE-Proton9-2 is added.
        let catalog_v2 = non_steam_runtime_catalog_from(
            true,
            [
                ("GE-Proton9-2".to_owned(), "GE-Proton 9-2".to_owned()),
                ("GE-Proton9-1".to_owned(), "GE-Proton 9-1".to_owned()),
            ],
        );

        // 1. Custom shortcut with an existing unavailable stored pin.
        lib.custom.push(CustomGame {
            name: "Synthetic Runner".into(),
            exe: "/synthetic/runner".into(),
            start_dir: "/synthetic".into(),
            args: "--initial".into(),
            owner_account_id: Some(owner),
            steam_app_id: Some(0x9000_0055),
            shortcut_compat: Some("Proton-Old-7.0".into()),
            ..Default::default()
        });
        let key = lib.custom[0].key();
        let draft = lib.shortcut_property_draft(owner, key).unwrap();
        assert_eq!(draft.values.pin.as_deref(), Some("Proton-Old-7.0"));

        // Unrelated text save with unchanged broken pin succeeds even without an active catalog
        // and retains the exact broken pin untouched.
        let mut text_only = draft.values.clone();
        text_only.name = "Synthetic Runner Renamed".into();
        text_only.args = "--updated".into();
        let key2 = lib.commit_shortcut_properties(&draft, text_only.clone()).unwrap();
        let draft2 = lib.shortcut_property_draft(owner, key2).unwrap();
        assert_eq!(draft2.values.name, "Synthetic Runner Renamed");
        assert_eq!(draft2.values.args, "--updated");
        assert_eq!(draft2.values.pin.as_deref(), Some("Proton-Old-7.0"));
        assert_eq!(
            lib.resolve_shortcut_launch_by_key(key2).unwrap().compat_tool.as_deref(),
            Some("Proton-Old-7.0")
        );

        // Changing pin to a removed/unlisted tool or with no catalog is rejected without mutating state.
        let mut bad_pin = draft2.values.clone();
        bad_pin.pin = Some("Proton-Removed-8.0".into());
        assert!(lib.commit_shortcut_properties_in_catalog(&draft2, bad_pin.clone(), Some(&catalog_v2)).is_err());
        assert!(lib.commit_shortcut_properties_in_catalog(&draft2, bad_pin, None).is_err());
        assert_eq!(lib.shortcut_property_draft(owner, key2).unwrap(), draft2);

        // Changing pin to an active tool in catalog_v2 succeeds; resetting to Default (None) succeeds.
        let mut active_pin = draft2.values.clone();
        active_pin.pin = Some("GE-Proton9-2".into());
        let key3 = lib.commit_shortcut_properties_in_catalog(&draft2, active_pin, Some(&catalog_v2)).unwrap();
        let draft3 = lib.shortcut_property_draft(owner, key3).unwrap();
        assert_eq!(draft3.values.pin.as_deref(), Some("GE-Proton9-2"));
        let mut reset_default = draft3.values.clone();
        reset_default.pin = None;
        let key4 = lib.commit_shortcut_properties_in_catalog(&draft3, reset_default, Some(&catalog_v2)).unwrap();
        assert_eq!(lib.shortcut_property_draft(owner, key4).unwrap().values.pin, None);

        // 2. Active Decky-managed (plugin: true) shortcut: read-only fields reject edits,
        //    unchanged unavailable pin survives cover edit, and changed pin enforces active catalog.
        let plugin_shortcut = local::shortcuts::Shortcut {
            name: "Decky Managed Game".into(),
            exe: "/synthetic/decky/launcher".into(),
            start_dir: "/synthetic/decky".into(),
            launch_options: "--managed".into(),
            icon: String::new(),
            hidden: false,
            app_id: 0x8200_0099,
        };
        lib.apply_plugin_shortcuts_snapshot(
            owner,
            vec![(
                plugin_shortcut,
                local::shortcuts::ShortcutOrigin::Plugin {
                    source_plugin: "synthetic-decky".into(),
                    desktop_entry: String::new(),
                },
            )],
        );
        let plugin_key = lib.plugin_shortcuts.entries[0].key();
        let pd0 = lib.shortcut_property_draft(owner, plugin_key).unwrap();
        assert!(pd0.plugin);

        // Seed Proton-Old-7.0 while it is active in catalog_v1.
        let mut seed_pin = pd0.values.clone();
        seed_pin.pin = Some("Proton-Old-7.0".into());
        assert_eq!(
            lib.commit_shortcut_properties_in_catalog(&pd0, seed_pin, Some(&catalog_v1)).unwrap(),
            plugin_key
        );
        let pd1 = lib.shortcut_property_draft(owner, plugin_key).unwrap();
        assert_eq!(pd1.values.pin.as_deref(), Some("Proton-Old-7.0"));

        // Every read-only field edit on an active Decky shortcut is rejected even with valid catalog_v2.
        let readonly_mutations: [fn(&mut ShortcutPropertyValues); 4] = [
            |v| v.name.push_str(" edited"),
            |v| v.exe = "/synthetic/other".into(),
            |v| v.start_dir = "/synthetic/other".into(),
            |v| v.args = "--override".into(),
        ];
        for mutate in readonly_mutations {
            let mut edited = pd1.values.clone();
            mutate(&mut edited);
            assert!(
                lib.commit_shortcut_properties_in_catalog(&pd1, edited, Some(&catalog_v2)).is_err(),
                "Decky-managed read-only fields must remain immutable"
            );
        }

        // Unrelated cover edit preserves the unavailable stored pin without requiring it in catalog_v2.
        let mut clear_cover = pd1.values.clone();
        clear_cover.cover = Some(None);
        assert_eq!(
            lib.commit_shortcut_properties_in_catalog(&pd1, clear_cover, None).unwrap(),
            plugin_key
        );
        let pd2 = lib.shortcut_property_draft(owner, plugin_key).unwrap();
        assert_eq!(pd2.values.pin.as_deref(), Some("Proton-Old-7.0"));
        assert_eq!(pd2.values.cover, Some(None));

        // Changing Decky pin to a removed tool fails; changing to a live catalog_v2 tool succeeds.
        let mut bad_plugin_pin = pd2.values.clone();
        bad_plugin_pin.pin = Some("Proton-Gone-9.0".into());
        assert!(lib.commit_shortcut_properties_in_catalog(&pd2, bad_plugin_pin, Some(&catalog_v2)).is_err());

        let mut good_plugin_pin = pd2.values.clone();
        good_plugin_pin.pin = Some("GE-Proton9-1".into());
        assert_eq!(
            lib.commit_shortcut_properties_in_catalog(&pd2, good_plugin_pin, Some(&catalog_v2)).unwrap(),
            plugin_key
        );
        assert_eq!(
            lib.resolve_shortcut_launch_by_key(plugin_key).unwrap().compat_tool.as_deref(),
            Some("GE-Proton9-1")
        );
    }
}
