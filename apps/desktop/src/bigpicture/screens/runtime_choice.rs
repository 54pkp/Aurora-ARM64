//! Per-visit ARM64 tool picker. Resolve through the launcher's public tool
//! catalog, including legacy aliases. No prefix setup or trial launches.
use super::{AppId, BigPicture, Frame, Id, Rect, Ui, compact_row, compatibility_choices, heading, icons, paint, pos2, vec2, w};
use i18n::t;
use local::compat::{self, CompatTool};
use local::odin_storage::{self, LibraryId, StorageError};
use std::path::{Path, PathBuf};

const STORAGE: &str = "Storage changed. Select the library again.";
const PLATFORM: &str = "The saved compatibility choice is unavailable for this installation.";
const LIBRARY: &str = "The game folder is unavailable. Check the library drive or SD card.";
const GLOBAL: &str = "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game.";
const MISSING: &str = "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.";
const EMPTY: &str = "No compatible Proton installation was found. Check the library drive and installed tools.";
const RUNTIME: &str = "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.";
const EXEC: &str = "The selected Proton launcher is not executable. Check its permissions or select another version in Compatibility.";
const ENTRY: &str = "The Steam Linux Runtime entry point is not executable. Check its permissions or choose another Proton version.";
const ACCESS: &str = "Cannot read the compatibility tool or its runtime. Check library permissions and refresh.";

#[derive(Debug, PartialEq)]
enum Route<'a> {
    Linux,
    WrongBuild,
    Named(&'a str),
    Default,
}

fn route<'a>(choice: Option<&'a str>, native: Option<(bool, bool)>) -> Route<'a> {
    match (choice, native) {
        (None, Some((true, _))) | (Some(client::NATIVE), Some(_)) => Route::Linux,
        (Some(client::NATIVE), None) | (Some(_), Some((_, false))) => Route::WrongBuild,
        (None | Some(client::DEFAULT_PROTON), _) => Route::Default,
        (Some(name), _) => Route::Named(name),
    }
}

// Only the direct entry is executed by Aurora. The container may handle
// its Proton script differently. Mode bits alone never establish success.
fn problem(mode: std::io::Result<Option<u32>>, runtime: bool) -> Option<&'static str> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match mode {
        Ok(Some(bits)) if bits & 0o111 != 0 => None,
        Ok(Some(_)) => Some(if runtime { ENTRY } else { EXEC }),
        Err(e) if !matches!(e.kind(), NotFound | NotADirectory) => Some(ACCESS),
        _ => Some(if runtime { RUNTIME } else { MISSING }),
    }
}

// The container entry point can be on a different volume from its Proton
// script. Check the script too, without imposing the direct launcher mode.
fn container_script_issue(script: std::io::Result<bool>, missing: &'static str) -> Option<&'static str> {
    use std::io::ErrorKind::{NotFound, NotADirectory};
    match script {
        Ok(true) => None,
        Err(e) if !matches!(e.kind(), NotFound | NotADirectory) => Some(ACCESS),
        _ => Some(missing),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Check {
    choice: Option<String>,
    tool: Option<CompatTool>,
    runtime: Option<PathBuf>,
    linux: bool,
    issue: Option<&'static str>,
    source: Option<Source>,
}

impl Check {
    fn read(id: AppId, source: Result<Source, &'static str>, choice: Option<String>) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let mut result = Self { choice, tool: None, runtime: None, linux: false, issue: None, source: None };
        let source = match source {
            Ok(source) => source,
            Err(error) => {
                result.issue = Some(error);
                return result;
            }
        };
        let request = route(result.choice.as_deref(), source.native);
        result.source = Some(source);
        match request {
            Route::Linux => result.linux = true,
            Route::WrongBuild => result.issue = Some(PLATFORM),
            Route::Default | Route::Named(_) => {
                let root = local::find_steam_root();
                let global = client::proton_override();
                let (name, missing) = match request {
                    Route::Named(name) => (Some(name), MISSING),
                    _ if global.is_some() => (global.as_deref(), GLOBAL),
                    _ => (None, EMPTY),
                };
                let tool = root.as_ref().and_then(|root| match name {
                    Some(name) => compat::named_tool(root, name),
                    None => compat::tool_for(root, id),
                });
                if let Some(tool) = tool {
                    let runtime = tool.runtime_app.filter(|&app| app != 0);
                    result.runtime = runtime.and_then(|app| compat::app_dir(root.as_ref()?, app)).map(|p| p.join("_v2-entry-point"));
                    let path = if runtime.is_some() { result.runtime.clone() } else { Some(tool.script()) };
                    result.issue = match path {
                        Some(path) => problem(path.metadata().map(|m| m.is_file().then(|| m.permissions().mode())), runtime.is_some()),
                        None => Some(RUNTIME),
                    };
                    if runtime.is_some() && result.issue.is_none() {
                        result.issue = container_script_issue(tool.script().metadata().map(|m| m.is_file()), missing);
                    }
                    result.tool = Some(tool);
                } else {
                    result.issue = Some(missing);
                }
            }
        }
        result
    }

    fn matches(&self, key: Option<&str>) -> bool {
        match self.choice.as_deref() {
            None => key.is_none(),
            Some(saved @ (client::NATIVE | client::DEFAULT_PROTON)) => key == Some(saved),
            Some(saved) => key.is_some_and(|k| k.eq_ignore_ascii_case(self.tool.as_ref().map_or(saved, |t| t.name.as_str()))),
        }
    }

    fn unchanged(&self, fresh: &Self, saved: &Option<String>, current: &Option<String>) -> bool {
        self.can_apply() && saved == current && self == fresh
    }

    fn can_apply(&self) -> bool {
        // Resetting a stale pin remains possible without a mounted tool.
        self.issue.is_none() || (self.choice.is_none() && self.source.is_some())
    }
}

#[derive(Clone)]
struct Picker {
    visit: Id,
    saved: Check,
    draft: Option<Check>,
    changed: bool,
}

fn clean(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(96).collect()
}

fn description(check: &Check) -> String {
    let name = match check.choice.as_deref() {
        None => t!("Automatic").to_string(),
        Some(client::NATIVE) => t!("Native (Linux)").to_string(),
        Some(client::DEFAULT_PROTON) => t!("Default Proton").to_string(),
        Some(name) => clean(name),
    };
    let label = if check.linux {
        t!("Linux games built for x86 may need FEX and guest libraries.").to_string()
    } else if let Some(tool) = &check.tool {
        clean(&tool.display)
    } else {
        String::new()
    };
    let mut line = if label.is_empty() || label == name { name } else { format!("{name} · {label}") };
    if let Some(issue) = check.issue {
        line.push_str(" — ");
        line.push_str(&i18n::tr_dyn(issue));
    }
    line
}

fn note(ui: &Ui, f: &Frame, y: &mut f32, text: &str) {
    let left = f.view.left() + f.pad;
    *y = paint::wrapped(ui.painter(), pos2(left, *y), text, w::font(20.0 * f.s), f.t.text_dim, f.view.width() - 2.0 * f.pad, usize::MAX)
        .bottom()
        + 16.0 * f.s;
}

fn row(bp: &mut BigPicture, ui: &Ui, f: &Frame, y: &mut f32, key: Id, icon: &str, label: &str, status: &str) -> bool {
    let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, *y), vec2((f.view.width() - 2.0 * f.pad).min(950.0 * f.s), 54.0 * f.s));
    *y += 62.0 * f.s;
    compact_row(bp, ui, f, key, rect, icon, label, status).activated
        && ui.is_enabled()
        && !bp.focus.moved
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && super::super::handoff::focused(ui.ctx())
}

#[derive(Clone, Debug, PartialEq)]
struct Source {
    volume: LibraryId,
    native: Option<(bool, bool)>,
}

fn pending_operation(state: &client::State, id: AppId) -> bool {
    state.moving.contains_key(&id)
        || state.restoring.as_ref().is_some_and(|r| r.app_id == id)
        || state
            .downloads
            .get(&id)
            .is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
}

// Probe only when opening, refreshing or explicitly selecting/applying.
// A missing Linux build alone cannot establish that Windows files exist.
fn source(bp: &BigPicture, f: &Frame, id: AppId, dir: &Path) -> Result<Source, &'static str> {
    let state = &f.app.state;
    if pending_operation(state, id) {
        return Err(STORAGE);
    }
    let app = state.apps.as_ref().and_then(|apps| apps.get(&id))
        .filter(|app| app.app_id == id && !app.is_dlc()).ok_or(PLATFORM)?;
    let game = bp.installation(f.app, id)
        .filter(|g| g.app_id == id && g.install_dir == dir
            && matches!(g.state, model::InstallState::Installed | model::InstallState::UpdateRequired))
        .ok_or(LIBRARY)?;
    let volume = match bp.slot.volume_for_action(f.app, id, super::MainAction::Play).map_err(|_| STORAGE)? {
        Some(volume) => volume,
        None => {
            let volume = match odin_storage::scanned_library(&game.library) {
                Ok(volume) => volume,
                Err(StorageError::ReadOnly | StorageError::PermissionDenied | StorageError::SpaceUnknown) => {
                    LibraryId::for_launch(&game.library).map_err(|_| STORAGE)?
                }
                Err(_) => return Err(STORAGE),
            };
            volume.check_launch(dir).map_err(|_| STORAGE)?;
            volume
        }
    };
    let native = client::compatibility_build(app, dir)?;
    Ok(Source { volume, native })
}

// No mutable application preference is touched until a separate Apply.
// Reopening the page, switching copies or changing the saved choice drops
// any pending edit. A different tool under the old name also needs review.
pub(super) fn show(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, dir: &Path, y: &mut f32) -> bool {
    let key = Id::unique("bp-runtime-picker");
    if id == 0 || f.app.state.steam_id == 0 || f.app.state.phase != client::state::Phase::LoggedIn
        || f.app.state.account == "demo" || f.app.state.launching == Some(id)
    {
        bp.compat_cache = None;
        bp.odin_display_cache = None;
        ui.ctx().data_mut(|d| d.remove::<Picker>(key));
        note(ui, f, y, t!("The saved compatibility choice is unavailable for this installation."));
        return false;
    }
    let has_app = f.app.state.apps.as_ref().is_some_and(|apps| apps.get(&id).is_some_and(|app| app.app_id == id && !app.is_dlc()));
    let pending = pending_operation(&f.app.state, id);
    let install_ready = bp.installation(f.app, id).is_some_and(|g| {
        g.app_id == id
            && g.install_dir == dir
            && matches!(g.state, model::InstallState::Installed | model::InstallState::UpdateRequired)
    });
    let visit = key.with((
        f.app.state.steam_id, id, dir, has_app, pending, install_ready, client::proton_override(), bp.page_since.to_bits(),
    ));
    let current = client::app_proton(id);
    let mut picker = ui
        .ctx()
        .data(|d| d.get_temp::<Picker>(key))
        .filter(|p| p.visit == visit && p.saved.choice == current && bp.compat_cache.as_ref().is_some_and(|c| c.0 == id))
        .unwrap_or_else(|| {
            bp.odin_display_cache = None;
            let checked = source(bp, f, id, dir);
            let native = checked.as_ref().ok().and_then(|s| s.native);
            let saved = Check::read(id, checked.clone(), current);
            let default = if native.is_some_and(|(_, win)| win) {
                // The generic menu cache may still describe a removed tool.
                let default = Check::read(id, checked.clone(), Some(client::DEFAULT_PROTON.into()));
                default.tool.as_ref().filter(|_| default.issue.is_none()).map(|t| clean(&t.display))
            } else {
                None
            };
            let mut builds = Vec::new();
            if checked.is_ok() && !matches!(native, Some((_, false)))
                && let Some(root) = local::find_steam_root()
            {
                // Keep the first matching registration, just like named_tool.
                let mut seen = std::collections::HashSet::new();
                for tool in compat::compat_tools(&root) {
                    if !matches!(tool.name.as_str(), "" | client::NATIVE | client::DEFAULT_PROTON)
                        && seen.insert(tool.name.to_ascii_lowercase())
                    {
                        builds.push((tool.name, clean(&tool.display)));
                    }
                }
            }
            bp.compat_cache = Some((id, native, default, builds));
            Picker { visit, saved, draft: None, changed: false }
        });

    let mut refresh = false;
    let editing = picker.draft.is_some();
    if let Some(draft) = &picker.draft {
        heading(ui, f, y, t!("Review launch preference"));
        if picker.changed {
            note(ui, f, y, t!("The launch options changed. Review them again before applying."));
        }
        note(ui, f, y, &description(draft));
        if draft.can_apply() {
            note(ui, f, y, t!("Apply saves this choice for this game. Cancel keeps the previous setting."));
        }
        let cancel = visit.with("cancel");
        bp.preferred = Some(cancel);
        if row(bp, ui, f, y, cancel, icons::X, t!("Cancel"), "") {
            refresh = true;
        } else if draft.can_apply() && row(bp, ui, f, y, visit.with("apply"), icons::CHECK, t!("Apply"), "") {
            let fresh = Check::read(id, source(bp, f, id, dir), draft.choice.clone());
            if draft.unchanged(&fresh, &picker.saved.choice, &client::app_proton(id)) {
                let _ = client::runtime_config::set_compat_tool(id, draft.choice.clone());
                refresh = true;
            } else {
                picker.changed = true;
                picker.draft = Some(fresh);
                bp.focus.current = Some(cancel);
                ui.ctx().request_repaint();
            }
        }
    } else {
        let (_, native, default, builds) = bp.compat_cache.as_ref().unwrap().clone();
        let selected = format!("{} · {}", t!("Selected"), description(&picker.saved));
        note(ui, f, y, &selected);
        if !has_app {
            note(ui, f, y, t!("Aurora checks the launch method when you press Play. Opening Steam requires confirmation each time."));
        }
        note(
            ui,
            f,
            y,
            t!(
                "Proton manages Wine for Windows games. Select a tool to review it. Automatic clears this game’s override and may use the global setting."
            ),
        );
        heading(ui, f, y, t!("Launch preference"));
        let choices = if picker.saved.source.is_some() {
            compatibility_choices(native, default.as_deref(), &builds)
        } else {
            bp.preferred = Some(visit.with("refresh"));
            Vec::new()
        };
        let mut installed_group = false;
        for (choice, label) in choices {
            if !installed_group && choice.is_some_and(|tool| !matches!(tool, client::NATIVE | client::DEFAULT_PROTON)) {
                heading(ui, f, y, t!("Installed Proton versions"));
                installed_group = true;
            }
            let selected = picker.saved.matches(choice);
            let item = visit.with(("choice", choice));
            if choice.is_none() || selected {
                bp.preferred = Some(item);
            }
            let icon = match (selected, picker.saved.issue.is_some()) {
                (true, true) => icons::WARNING,
                (true, false) => icons::CHECK,
                _ => icons::GEAR,
            };
            if row(bp, ui, f, y, item, icon, &label, if selected { t!("Selected") } else { "" }) && !selected {
                let fresh = Check::read(id, source(bp, f, id, dir), choice.map(String::from));
                picker.changed = fresh.source != picker.saved.source;
                picker.draft = Some(fresh);
                bp.focus.current = None;
                ui.ctx().request_repaint();
                break;
            }
        }
        refresh = picker.draft.is_none() && row(bp, ui, f, y, visit.with("refresh"), icons::REFRESH, t!("Refresh"), "");
    }
    if refresh {
        bp.compat_cache = None;
        bp.odin_display_cache = None;
        ui.ctx().request_repaint();
    }
    let show_display = !editing && !refresh && picker.draft.is_none() && picker.saved.source.is_some();
    ui.ctx().data_mut(|d| d.insert_temp(key, picker));
    show_display
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_follows_the_installed_build_but_never_rewrites_a_pin() {
        assert_eq!(route(None, Some((true, false))), Route::Linux);
        assert_eq!(route(Some("custom"), Some((true, false))), Route::WrongBuild);
        assert_eq!(route(Some(client::NATIVE), None), Route::WrongBuild);
        assert_eq!(route(Some(client::NATIVE), Some((false, true))), Route::Linux);
        assert_eq!(route(None, Some((false, true))), Route::Default);
        assert_eq!(route(Some(client::DEFAULT_PROTON), None), Route::Default);
        assert_eq!(route(Some("custom"), None), Route::Named("custom"));
    }

    #[test]
    fn runtime_and_direct_entry_have_distinct_failures() {
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        for runtime in [false, true] {
            assert_eq!(problem(Ok(Some(0o755)), runtime), None);
            assert_eq!(problem(Ok(Some(0o644)), runtime), Some(if runtime { ENTRY } else { EXEC }));
            assert_eq!(problem(Err(NotFound.into()), runtime), Some(if runtime { RUNTIME } else { MISSING }));
            assert_eq!(problem(Err(PermissionDenied.into()), runtime), Some(ACCESS));
        }
    }

    #[test]
    fn resolved_alias_is_selected_without_rewriting_it_and_changes_invalidate_apply() {
        let alias = Some("proton11_arm64".to_owned());
        let check = Check {
            choice: alias.clone(),
            tool: Some(CompatTool {
                app_id: Some(4_628_740),
                name: "proton_11-arm64".into(),
                display: "Proton 11".into(),
                dir: "/card/tool".into(),
                runtime_app: Some(4_185_400),
            }),
            runtime: Some("/card/runtime/_v2-entry-point".into()),
            linux: false,
            issue: None,
            source: None,
        };
        assert!(check.matches(Some("proton_11-arm64")));
        assert!(!check.matches(Some("proton_11")));
        assert_eq!(check.choice, alias);
        let mut newer = check.clone();
        assert!(check.unchanged(&newer, &alias, &alias));
        assert!(!check.unchanged(&newer, &alias, &None));
        newer.runtime = Some("/other/runtime/_v2-entry-point".into());
        assert!(!check.unchanged(&newer, &alias, &alias));
        newer.issue = Some(RUNTIME);
        assert!(!newer.can_apply());
        newer.choice = None;
        assert!(!newer.can_apply()); // Missing source must block even an automatic reset.
        let absent = Check::read(7, Err(STORAGE), None);
        assert!(!absent.can_apply());
    }

    #[test]
    fn container_checks_script_separately_from_runtime_entry() {
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        assert_eq!(container_script_issue(Ok(true), MISSING), None);
        assert_eq!(container_script_issue(Ok(false), MISSING), Some(MISSING));
        assert_eq!(container_script_issue(Err(NotFound.into()), GLOBAL), Some(GLOBAL));
        assert_eq!(container_script_issue(Err(PermissionDenied.into()), MISSING), Some(ACCESS));
    }

    #[test]
    fn runtime_picker_tracks_only_active_operations_for_this_game() {
        let mut state = client::State::default();
        state.downloads.insert(42, model::DownloadStatus {
            app_id: 42, phase: model::DownloadPhase::Verifying, ..Default::default()
        });
        assert!(pending_operation(&state, 42));
        assert!(!pending_operation(&state, 43));
        for phase in [model::DownloadPhase::Done, model::DownloadPhase::Failed] {
            state.downloads.get_mut(&42).unwrap().phase = phase;
            assert!(!pending_operation(&state, 42));
        }
    }
}
