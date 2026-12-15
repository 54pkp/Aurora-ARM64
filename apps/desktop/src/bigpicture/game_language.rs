//! Per-title language is a library preference, separate from the shell locale.
//! Only an explicit confirmation queues content. Reading this page never installs it.
use super::paint;
use super::screens::{compact_row, heading, with_library};
use super::{BigPicture, Frame, Page};
use client::game_language::{choices, in_game_only};
use egui::{Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, InstallState, InstalledGame, OwnedApp};
use std::path::PathBuf;
use ui::{icons, widgets as w};

pub(crate) fn label(key: &str) -> &str {
    match key {
        "arabic" => t!("Arabic"),
        "bulgarian" => t!("Bulgarian"),
        "schinese" => t!("Simplified Chinese"),
        "tchinese" => t!("Traditional Chinese"),
        "czech" => t!("Czech"),
        "danish" => t!("Danish"),
        "dutch" => t!("Dutch"),
        "english" => t!("English"),
        "finnish" => t!("Finnish"),
        "french" => t!("French"),
        "german" => t!("German"),
        "greek" => t!("Greek"),
        "hungarian" => t!("Hungarian"),
        "indonesian" => t!("Indonesian"),
        "italian" => t!("Italian"),
        "japanese" => t!("Japanese"),
        "koreana" => t!("Korean"),
        "malay" => t!("Malay"),
        "norwegian" => t!("Norwegian"),
        "polish" => t!("Polish"),
        "portuguese" => t!("Portuguese (Portugal)"),
        "brazilian" => t!("Portuguese (Brazil)"),
        "romanian" => t!("Romanian"),
        "russian" => t!("Russian"),
        "spanish" => t!("Spanish (Spain)"),
        "latam" => t!("Spanish (Latin America)"),
        "swedish" => t!("Swedish"),
        "thai" => t!("Thai"),
        "turkish" => t!("Turkish"),
        "ukrainian" => t!("Ukrainian"),
        "vietnamese" => t!("Vietnamese"),
        "catalan" => t!("Catalan"),
        "irish" => t!("Irish"),
        "persian" => t!("Persian"),
        "welsh" => t!("Welsh"),
        _ => key,
    }
}

/// Capture exactly the selected installation and currently mounted branch.
/// This never applies a pending beta, DLC selection, platform or library move.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Update {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    target: Option<client::download::odin::Target>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    owner: model::SteamId,
    id: AppId,
    language: String,
    library: PathBuf,
    branch: String,
    installed_build: u64,
    target_build: u64,
    previous: Option<String>,
    depots: Vec<(u32, u64)>,
}

impl Update {
    fn plan(app: &OwnedApp, game: &InstalledGame, chosen: &str, state: &super::manage::ManageState) -> Option<Self> {
        let (build, branch) = &state.installed_build;
        if game.app_id != app.app_id
            || state.app_id != Some(game.app_id)
            || *build == 0
            || state.installed_depots.is_empty()
            || !matches!(game.state, InstallState::Installed | InstallState::UpdateRequired)
            || chosen.is_empty()
            || !choices(app).iter().any(|name| name == chosen)
            || state
                .installed_language
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case(chosen))
            || game.library.as_os_str().is_empty()
            || app.install_dir.is_empty()
            || game.install_dir != game.library.join("steamapps/common").join(&app.install_dir)
            || app.install_dir.contains(['/', '\\'])
            || matches!(app.install_dir.as_str(), "." | "..")
        {
            return None;
        }
        let target = app
            .branches
            .iter()
            .find(|b| &b.name == branch && !b.password && b.build_id > 0)?;
        if !app.depots.iter().any(|d| {
            d.dlc_app.is_none()
                && d.is_global_realm()
                && !d.shared_install
                && !d.low_violence
                && state.installed_depots.iter().any(|p| p.depot == d.id)
                && d.manifest(branch).is_some()
        }) {
            return None;
        }
        let mut depots: Vec<_> = state.installed_depots.iter().map(|d| (d.depot, d.manifest)).collect();
        depots.sort_unstable();
        Some(Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            owner: 0,
            id: game.app_id,
            language: chosen.to_owned(),
            library: game.library.clone(),
            branch: branch.clone(),
            installed_build: *build,
            target_build: target.build_id,
            previous: state.installed_language.clone(),
            depots,
        })
    }

    fn request(&self, root: &std::path::Path) -> client::download::InstallRequest {
        client::download::InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: self.target.clone(),
            app_id: self.id,
            library: self.library.clone(),
            steam_root: if root.as_os_str().is_empty() {
                self.library.clone()
            } else {
                root.to_owned()
            },
            branch: self.branch.clone(),
            language: self.language.clone(),
            skip_dlc: Vec::new(),
            add_dlc: Vec::new(),
            platform: String::new(),
        }
    }
}

fn paragraph(ui: &Ui, f: &Frame, y: &mut f32, width: f32, text: &str) {
    let line = paint::wrapped(
        ui.painter(),
        pos2(f.view.left() + f.pad, *y),
        text,
        w::font(20.0 * f.s),
        f.t.text_dim,
        width,
        usize::MAX,
    );
    *y = line.bottom() + 16.0 * f.s;
}

fn next_update(bp: &mut BigPicture, f: &mut Frame, id: AppId, language: &str, busy: bool) -> Option<Update> {
    if busy || f.app.demo || !f.app.state.online() || language.is_empty() {
        return None;
    }
    let game = bp.installation(f.app, id)?;
    let app = f.app.state.apps.as_ref()?.get(&id)?;
    let plan = Update::plan(app, game, language, &bp.manage);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let plan = plan.map(|mut update| {
        update.owner = f.app.state.steam_id;
        update
    });
    plan
}

fn missing_language_notice(saved: &str) -> String {
    let warning = t!("The saved language is missing from this version's list.");
    let key = saved.trim().to_ascii_lowercase();
    if client::game_language::platform_key(&key) {
        format!("{} · {warning}", label(&key))
    } else {
        warning.to_owned()
    }
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1040.0 * s);
    let mut y = top + 20.0 * s;
    let (current, busy) = with_library(f.app, f.actions, |lib, cx| {
        (lib.game_manage_snapshot(id).language, lib.is_app_busy(cx, id))
    })
    .unwrap_or_else(|| (String::new(), true));
    let installed = bp.installation(f.app, id);
    bp.manage.refresh_if_needed(id, installed, &f.app.local.libraries, busy);
    bp.bg_want = Some(id);
    let owned = f.app.state.apps.as_ref().and_then(|apps| apps.get(&id));
    let options = owned.map(choices).unwrap_or_default();
    let extras = owned.map(in_game_only).unwrap_or_default();
    heading(ui, f, &mut y, t!("Game language"));
    paragraph(
        ui,
        f,
        &mut y,
        width,
        t!("This preference applies to the next installation or update. It does not change the menu language."),
    );
    if !current.is_empty() && !options.contains(&current) {
        paragraph(
            ui,
            f,
            &mut y,
            width,
            &missing_language_notice(&current),
        );
    }
    if let Some(update) = next_update(bp, f, id, &current, busy) {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 54.0 * s));
        if compact_row(
            bp,
            ui,
            f,
            Id::unique(("language-update", id)),
            rect,
            icons::DOWNLOAD,
            &t!("Update to use {language}", language = label(&current)),
            "",
        )
        .activated
        {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let update = {
                let mut selected = update;
                match bp.installation(f.app, id).filter(|g| g.library == selected.library)
                    .ok_or(local::odin_storage::StorageError::GameMissing).and_then(client::download::odin::Target::update)
                {
                    Ok(target) => selected.target = Some(target),
                    Err(error) => {
                        f.actions.push(extensions::Action::Toast(crate::builtin::library::install_storage::message(error).into()));
                        return y - top + 64.0 * s;
                    }
                }
                selected
            };
            bp.open(Page::LanguageUpdate(update), f.now);
        }
        y += 64.0 * s;
    }
    let installed = bp.manage.installed_language.clone();
    for code in std::iter::once("").chain(options.iter().map(String::as_str)) {
        let row = Id::unique(("game-language", id, code));
        let selected = current == code;
        if code.is_empty() || selected {
            bp.preferred = Some(row);
        }
        let title = if code.is_empty() {
            t!("Keep game language")
        } else {
            label(code)
        };
        let status = if code.is_empty() {
            installed.as_deref().map(label).unwrap_or("")
        } else if installed.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(code)) {
            t!("Installed")
        } else if selected {
            t!("Selected")
        } else {
            ""
        };
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 54.0 * s));
        let icon = if selected { icons::CHECK } else { icons::GLOBE };
        if compact_row(bp, ui, f, row, rect, icon, title, status).activated && !selected {
            with_library(f.app, f.actions, |lib, _| lib.set_game_language(id, code));
        }
        y += 62.0 * s;
    }
    if !extras.is_empty() {
        y += 14.0 * s;
        let start = y;
        heading(ui, f, &mut y, t!("In-game language options"));
        paragraph(
            ui,
            f,
            &mut y,
            width,
            t!("Check the game settings for these languages. They cannot be selected here."),
        );
        let names = extras.iter().map(|id| label(id)).collect::<Vec<_>>().join("  ·  ");
        paragraph(ui, f, &mut y, width, &names);
        // Last selectable item may be a screenful above the store-only notes.
        // Keep the notes reachable by D-pad without pretending they toggle.
        let area = Rect::from_min_size(pos2(left, start), vec2(width, y - start));
        let hit = bp.focus.item(
            ui,
            Id::unique(("game-language-info", id)),
            area,
            ui.clip_rect(),
            super::focus::Place::Page,
        );
        if hit.focused {
            bp.focus.ring_around(area.expand(6.0 * s), 10.0 * s);
        }
    }
    y - top + 22.0 * s
}

pub(super) fn confirm(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, update: Update) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1040.0 * s);
    let mut y = top + 24.0 * s;
    let id = update.id;
    let title = f
        .app
        .state
        .app_name(id)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("App {id}"));
    heading(ui, f, &mut y, &t!("Update {game}?", game = title));
    paragraph(
        ui,
        f,
        &mut y,
        width,
        t!(
            "The download may include game updates as well as language files. Your library, platform and branch will stay the same."
        ),
    );
    let mut old = vec![
        t!("Current installation").to_owned(),
        update.branch.clone(),
        update.installed_build.to_string(),
    ];
    if let Some(lang) = &update.previous {
        old.push(label(lang).to_owned());
    }
    paragraph(ui, f, &mut y, width, &old.join("  ·  "));
    let new = format!(
        "{}  ·  {}  ·  {}",
        t!("Language on next update"),
        label(&update.language),
        update.target_build
    );
    paragraph(ui, f, &mut y, width, &new);
    paragraph(ui, f, &mut y, width, &update.library.display().to_string());
    let cancel = Id::unique(("language-cancel", id));
    bp.preferred = Some(cancel);
    let rect = Rect::from_min_size(pos2(left, y), vec2(width, 56.0 * s));
    if compact_row(bp, ui, f, cancel, rect, icons::GLOBE, t!("Cancel"), "").activated {
        bp.back(f.now);
    } else if compact_row(
        bp,
        ui,
        f,
        Id::unique(("language-accept", id)),
        rect.translate(vec2(0.0, 66.0 * s)),
        icons::DOWNLOAD,
        t!("Download update"),
        "",
    )
    .activated
    {
        // Re-read the installation on the actual affirmative action, even when
        // the page was rendered recently. A removed SD card must cancel it.
        let (choice, busy) = with_library(f.app, f.actions, |lib, cx| {
            (lib.game_manage_snapshot(id).language, lib.is_app_busy(cx, id))
        })
        .unwrap_or_else(|| (String::new(), true));
        let game = bp.installation(f.app, id);
        bp.manage.app_id = None;
        bp.manage.refresh_if_needed(id, game, &f.app.local.libraries, busy);
        let folder_present = game.is_some_and(|g| g.install_dir.is_dir());
        let current = folder_present.then(|| next_update(bp, f, id, &choice, busy)).flatten();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let current = current.and_then(|mut plan| {
            let target = update.target.as_ref()?;
            target.check(id).ok()?;
            plan.target = Some(target.clone());
            Some(plan)
        });
        let valid = current.as_ref() == Some(&update);
        if valid {
            f.app
                .client
                .send(client::Command::Install(update.request(&f.app.local.steam_root)));
            f.actions.push(extensions::Action::Toast(t!("Added to downloads").into()));
        } else {
            f.actions.push(extensions::Action::Toast(
                t!("The game or its installation has changed. Return to the game and try again.").into(),
            ));
        }
        bp.back(f.now);
    }
    y - top + 155.0 * s
}

#[cfg(test)]
mod tests {
    use super::super::manage::ManageState;
    use super::*;
    use crate::builtin::library::Library;
    use std::fs;

    #[test]
    fn game_language_missing_preference_identifies_only_known_languages() {
        assert!(missing_language_notice("tchinese").starts_with(label("tchinese")));
        assert!(missing_language_notice("schinese").starts_with(label("schinese")));
        assert!(!missing_language_notice("custom_pack").contains("custom_pack"));
    }

    #[test]
    fn game_language_interface_ids_have_labels_and_settings_are_per_game() {
        for id in client::game_language::PLATFORM {
            assert_ne!(label(id), *id);
        }
        let mut lib = Library::default();
        lib.set_game_language(42, "japanese");
        lib.set_game_language(43, "schinese");
        lib.set_game_language(42, "welsh");
        assert_eq!(lib.game_manage_snapshot(42).language, "japanese");
        lib.set_game_language(42, "");
        assert_eq!(lib.game_manage_snapshot(42).language, "");
        assert_eq!(lib.game_manage_snapshot(43).language, "schinese");
    }

    #[test]
    fn game_language_update_keeps_card_branch_and_platform_and_rechecks_media() {
        let tmp = tempfile::tempdir().unwrap();
        let card = tmp.path().join("card");
        let root = tmp.path().join("internal");
        let folder = card.join("steamapps/common/Demo");
        fs::create_dir_all(&folder).unwrap();
        let file = card.join("steamapps/appmanifest_42.acf");
        let original = r#""AppState" {
            "appid" "42" "installdir" "Demo" "buildid" "11" "StateFlags" "4"
            "InstalledDepots" { "43" { "manifest" "111" "size" "4096" } }
            "UserConfig" { "language" "japanese" "BetaKey" "preview" }
        }"#;
        fs::write(&file, original).unwrap();
        let mut game = InstalledGame {
            app_id: 42,
            name: "Demo".into(),
            install_dir: folder,
            library: card.clone(),
            size_on_disk: 4096,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        };
        let mut app = OwnedApp {
            app_id: 42,
            name: "Demo".into(),
            install_dir: "Demo".into(),
            supported_languages: vec!["japanese".into(), "schinese".into(), "welsh".into()],
            branches: vec![model::Branch {
                name: "preview".into(),
                build_id: 12,
                ..Default::default()
            }],
            depots: vec![model::DepotInfo {
                id: 43,
                os: "linux".into(),
                manifests: vec![("preview".into(), 222, 8192)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let read = |game: &InstalledGame| {
            let mut state = ManageState::default();
            state.refresh_if_needed(42, Some(game), &[], false);
            state
        };
        let state = read(&game);
        let plan = Update::plan(&app, &game, "schinese", &state).unwrap();
        let req = plan.request(&root);
        assert_eq!(req.library, card);
        assert_eq!(req.steam_root, root);
        assert_eq!(req.branch, "preview");
        assert!(req.add_dlc.is_empty() && req.skip_dlc.is_empty());
        assert_eq!(
            client::download::platform_for(&app, &req, &std::collections::HashSet::from([43])),
            "linux"
        );
        assert_eq!(req.language, "schinese");
        for unsupported in ["", "japanese", "welsh", "english"] {
            assert!(Update::plan(&app, &game, unsupported, &state).is_none());
        }
        app.branches[0].password = true;
        assert!(Update::plan(&app, &game, "schinese", &state).is_none());
        app.branches[0].password = false;
        app.branches[0].build_id += 1;
        assert_ne!(Update::plan(&app, &game, "schinese", &state).as_ref(), Some(&plan));
        app.branches[0].build_id -= 1;
        game.state = InstallState::Downloading;
        assert!(Update::plan(&app, &game, "schinese", &state).is_none());
        game.state = InstallState::Installed;
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        fs::write(&file, original.replace("111", "777")).unwrap();
        assert_ne!(Update::plan(&app, &game, "schinese", &read(&game)).as_ref(), Some(&plan));
        fs::rename(&card, tmp.path().join("ejected")).unwrap();
        assert!(Update::plan(&app, &game, "schinese", &read(&game)).is_none());
        assert!(!card.exists() && !root.exists());
    }
}
