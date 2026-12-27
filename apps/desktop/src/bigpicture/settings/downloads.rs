//! Download and storage settings.
use super::*;
use super::super::Tab;
use super::system::{report_settings_save, save_settings_json};

mod queue_readout;

pub(super) fn downloads_rows(f: &mut Frame, flags: AppFlags, steam_launcher: bool) -> Vec<Row> {
    let read_queue = steam_launcher && client::STANDALONE_ARM;
    let demo = f.app.demo;
    let mut queue_rows = None;
    let mut preference_rows = None;
    let snapshot = with_downloads(f, |d, cx| {
        preference_rows = Some(queue_readout::preferences(d, cx.state));
        // One typed extension + State snapshot for the readout. It has no
        // access to the mutable Ctx, including the existing region probe.
        if read_queue {
            queue_rows = Some(queue_readout::read(d, cx.state, demo));
        }
        (d.tv_settings(), d.tv_regions(cx))
    });
    let scope = steam_launcher.then(|| DownloadScope::observe(f));
    let extension_available = snapshot.is_some();
    let mut rows = download_settings_rows(flags.auto_updates, snapshot, scope);
    if let Some(readout) = preference_rows { rows.extend(readout); }
    if let Some(scope) = scope.filter(|s| s.online && s.owner != 0 && extension_available && !demo) {
        rows.push(action_row("dl-retry-preferences", icons::REFRESH, t!("Retry current download settings request"),
            act(move |bp, f, ctx| {
                if !scope.owns_row(bp, f) { return; }
                with_downloads(f, |d, cx| d.tv_retry_preferences(cx));
                ctx.request_repaint();
            })));
    }
    if read_queue {
        rows.extend(queue_rows.unwrap_or_else(queue_readout::unavailable));
    }
    rows
}

type DownloadSnapshot = (DownloadSettings, Vec<(String, String)>);

// UI-only state. No account identifier is included in exposed menu keys, and
// changing account or connection clears the advanced foldout.
#[derive(Clone, Copy)]
struct DownloadScope {
    owner: model::SteamId,
    online: bool,
    // Actor login/reconnect generation; distinct from the UI focus key.
    login_epoch: u64,
    epoch: u64,
    expanded: bool,
}

thread_local! {
    static VIEW_SCOPE: std::cell::Cell<Option<DownloadScope>> = const { std::cell::Cell::new(None) };
}

impl DownloadScope {
    fn next(previous: Option<Self>, owner: model::SteamId, online: bool, login_epoch: u64) -> Self {
        if let Some(old) = previous
            && (old.owner, old.online, old.login_epoch) == (owner, online, login_epoch)
        {
            return old;
        }
        Self {
            owner, online, login_epoch,
            epoch: previous.map_or(0, |old| old.epoch.wrapping_add(1)), expanded: false,
        }
    }

    fn observe(f: &Frame<'_>) -> Self {
        VIEW_SCOPE.with(|view| {
            let state = &f.app.state;
            let generation = if client::STANDALONE_ARM { state.launch_epoch } else { 0 };
            let scope = Self::next(view.get(), state.steam_id, state.online(), generation);
            view.set(Some(scope));
            scope
        })
    }

    fn owns_row(self, bp: &BigPicture, f: &Frame<'_>) -> bool {
        let current = Self::observe(f);
        bp.is_steam_skin() && !bp.in_game() && bp.page() == Page::Settings
            && bp.settings.section == DOWNLOADS
            && (self.owner, self.online, self.login_epoch, self.epoch)
                == (current.owner, current.online, current.login_epoch, current.epoch)
    }

    fn key(self, id: &str) -> String {
        format!("{}:{id}", self.epoch)
    }
}

// Listed menus commit a new choice by index. A directional preview, stale
// index, or reselect of the active value must not dispatch a settings write.
fn new_pick(change: ChoiceChange, count: usize, selected: Option<usize>) -> Option<usize> {
    let ChoiceChange::Pick(index) = change else { return None };
    (index < count && selected != Some(index)).then_some(index)
}

fn update_policy_row(auto_updates: bool, scope: DownloadScope) -> Row {
    let labels = [
        t!("Only update when I choose or launch a game"),
        t!("Automatic updates"),
    ];
    let selected = usize::from(auto_updates);
    choice(
        "dl-auto-updates", t!("Game update timing"),
        t!("Global automatic update gate. When enabled, each game's launch-only or priority policy applies."),
        labels[selected].to_string(), selected == 0, selected == 1,
        keyed_menu_step(
            [("manual", labels[0]), ("automatic", labels[1])].map(|(id, label)| (scope.key(id), label.to_string())),
            Some(selected),
            move |bp, f, ctx, change| {
                let Some(next) = new_pick(change, 2, Some(selected)) else { return };
                if !scope.owns_row(bp, f) { return; }
                // The app already persists this flag and forwards it to the
                // real scheduler via Command::SetAutoDownloads.
                let flags = f.app.shared_flags();
                let mut flags = flags.lock().unwrap_or_else(|e| e.into_inner());
                if flags.auto_updates == auto_updates {
                    flags.auto_updates = next == 1;
                    ctx.request_repaint();
                }
            },
        ),
    )
}

fn download_settings_rows(
    auto_updates: bool, snapshot: Option<DownloadSnapshot>, scope: Option<DownloadScope>,
) -> Vec<Row> {
    assemble_download_rows(auto_updates, snapshot, scope, append_platform_download_rows)
}

fn assemble_download_rows(
    auto_updates: bool, snapshot: Option<DownloadSnapshot>, scope: Option<DownloadScope>,
    independent: impl FnOnce(&mut Vec<Row>, bool),
) -> Vec<Row> {
    let mut out = vec![scope.map_or_else(|| toggle(
        "dl-auto-updates",
        t!("Automatic updates"),
        t!("Keep installed games up to date. Turn off to update only when you choose (or when you launch a game)."),
        auto_updates,
        flag(|x| &mut x.auto_updates),
    ), |scope| update_policy_row(auto_updates, scope))];
    if let Some(scope) = scope {
        out.push(action_row(
            "dl-update-exceptions", icons::BOOKS, t!("Set a game's update policy in Library"),
            act(move |bp, f, ctx| {
                if scope.owns_row(bp, f) {
                    // Don't choose a game or write a preference on the user's
                    // behalf; Library gives access to Manage > Updates.
                    bp.open(Page::Tab(Tab::Library), f.now);
                    ctx.request_repaint();
                }
            }),
        ));
    }
    if let Some((s, regions)) = snapshot {
        append_extension_download_rows(&mut out, s, regions, scope);
    } else {
        out.push(Row::Info {
            label: t!("Download settings").into(),
            value: t!("The downloads extension is unavailable. Its settings cannot be changed.").into(),
        });
        // Never invent values or build actions for an unavailable backend.
        let schedule = if client::STANDALONE_ARM { t!("Queue automatic updates only between") }
            else { t!("Only auto-update games between") };
        for label in [t!("Allow downloads while playing"), t!("Download region"), t!("Limit bandwidth"),
            schedule, t!("Parallel connections"), t!("Show speeds in bits per second")] {
            out.push(Row::Info { label: label.into(), value: t!("Unavailable").into() });
        }
    }
    if let Some(scope) = scope {
        // Keep the foldout focusable when opening/closing. This is not a
        // persisted setting and does not send a command to the backend.
        let label = if scope.expanded { t!("Hide advanced download settings") }
            else { t!("Show advanced download settings") };
        let row = action_row("dl-advanced", icons::DOWNLOAD, label, act(move |bp, f, ctx| {
            if !scope.owns_row(bp, f) { return; }
            VIEW_SCOPE.with(|view| {
                if let Some(mut current) = view.get() {
                    current.expanded = !current.expanded;
                    view.set(Some(current));
                }
            });
            ctx.request_repaint();
        }));
        let before = out.iter().position(|row| {
            matches!(row, Row::Choice { key, .. } if key == "dl-advanced-connections")
        }).unwrap_or(out.len());
        out.insert(before, row);
    }
    // These prefs use their own provider, not the downloads extension.
    independent(&mut out, scope.is_none_or(|view| view.expanded));
    out
}

fn native_region_catalog(regions: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut seen = std::collections::BTreeSet::new();
    seen.insert("auto".to_string());
    let catalog = regions.into_iter().filter(|(id, _)| !id.is_empty() && seen.insert(id.clone()));
    std::iter::once(("auto".to_string(), t!("Automatic (recommended)").to_string()))
        .chain(catalog).collect()
}

fn native_region_row(saved: String, regions: Vec<(String, String)>, scope: DownloadScope) -> Row {
    let catalog = native_region_catalog(regions);
    let selected = catalog.iter().position(|(id, _)| *id == saved);
    let label = t!("Download region");
    let value = selected.map_or_else(|| saved.clone(), |index| catalog[index].1.clone());
    if scope.owner == 0 || !scope.online || catalog.len() == 1 {
        return Row::Info { label: label.into(),
            value: format!("{value} · {}", t!("Region list unavailable.")) };
    }

    let entries = catalog.iter().map(|(id, name)| (scope.key(id), name.clone())).collect::<Vec<_>>();
    choice(
        "dl-region", label, t!("Measured from this PC: the closest servers usually download fastest."),
        value, selected == Some(0), selected == Some(catalog.len() - 1),
        keyed_menu_step(entries, selected, move |bp, f, ctx, change| {
            let Some(index) = new_pick(change, catalog.len(), selected) else { return };
            if !scope.owns_row(bp, f) { return; }
            let chosen = &catalog[index].0;
            with_downloads(f, |d, cx| {
                let mut current = d.tv_settings();
                // If the saved setting changed or the provider withdrew an
                // item while the picker was open, do not write a stale value.
                if current.region != saved { return; }
                let live = native_region_catalog(d.tv_regions(cx));
                if live.len() <= 1 || !live.iter().any(|(id, _)| id == chosen) { return; }
                current.region.clone_from(chosen);
                d.tv_apply(cx, current);
                ctx.request_repaint();
            });
        }),
    )
}

fn append_extension_download_rows(
    out: &mut Vec<Row>, s: DownloadSettings, regions: Vec<(String, String)>, scope: Option<DownloadScope>,
) {
    use crate::builtin::downloads::download_step;
    let region = if s.region == "auto" {
        t!("Automatic (recommended)").to_string()
    } else {
        regions.iter().find(|(id, _)| *id == s.region).map(|(_, n)| n.clone()).unwrap_or_else(|| s.region.clone())
    };
    let mut ids: Vec<String> = std::iter::once("auto".to_string()).chain(regions.iter().map(|(id, _)| id.clone())).collect();
    // Keep a saved region reachable while the result list is empty or has changed.
    if !ids.contains(&s.region) {
        ids.insert(1, s.region.clone());
    }
    let at = ids.iter().position(|i| *i == s.region).unwrap_or(0);
    let count = ids.len();
    out.extend([
        toggle(
            "dl-while-playing",
            t!("Allow downloads while playing"),
            t!("When disabled, Aurora pauses its own downloads while a game is running."),
            s.while_playing,
            dl(|d| d.while_playing = !d.while_playing),
        ),
        if let Some(scope) = scope {
            native_region_row(s.region.clone(), regions, scope)
        } else if regions.is_empty() {
            // A saved id is still useful, but an empty measurement is not a
            // current menu of servers. Other extension settings remain active.
            Row::Info { label: t!("Download region").into(),
                value: format!("{region} · {}", t!("Region list unavailable.")) }
        } else { choice(
            "dl-region",
            t!("Download region"),
            t!("Measured from this PC: the closest servers usually download fastest."),
            region,
            at == 0,
            at + 1 >= count,
            keyed_menu_step(ids.iter().map(|id| {
                    let label = if id == "auto" { t!("Automatic (recommended)").to_owned() }
                        else { regions.iter().find(|(key, _)| key == id).map(|(_, name)| name.clone()).unwrap_or_else(|| id.clone()) };
                    (id.clone(), label)
                }).collect::<Vec<_>>(), ids.iter().position(|id| id == &s.region), move |_, f, _, change| {
                let next_idx = change.index(count, at);
                let chosen = ids[next_idx].clone();
                with_downloads(f, |d, cx| {
                    let mut st = d.tv_settings();
                    st.region = chosen;
                    d.tv_apply(cx, st);
                });
            }),
        ) },
        toggle("dl-limit-bw", t!("Limit bandwidth"), "", s.limit_bandwidth, dl(|d| d.limit_bandwidth = !d.limit_bandwidth)),
    ]);
    if s.limit_bandwidth {
        let speeds: &'static [u32] = if client::STANDALONE_ARM {
            &[256, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000]
        } else { &SPEEDS_KBPS };
        let speed_idx = speeds.iter().position(|x| *x == s.limit_kbps).unwrap_or(0);
        let shown = if client::STANDALONE_ARM {
            format!("{} KiB/s", s.limit_kbps)
        } else { format!("{:.1} MB/s", s.limit_kbps as f32 / 1000.0) };
        out.push(choice(
            "dl-speed",
            t!("Speed limit"),
            "",
            shown,
            if client::STANDALONE_ARM { s.limit_kbps <= speeds[0] } else { speed_idx == 0 },
            if client::STANDALONE_ARM { s.limit_kbps >= speeds[speeds.len() - 1] } else { speed_idx + 1 >= speeds.len() },
            menu_step(speeds.iter().map(|&speed| if client::STANDALONE_ARM {
                format!("{speed} KiB/s")
            } else { format!("{:.1} MB/s", speed as f32 / 1000.0) }),
            speeds.iter().position(|speed| *speed == s.limit_kbps), move |_, f, _, change| {
                with_downloads(f, |d, cx| {
                    let mut st = d.tv_settings();
                    st.limit_kbps = match change {
                        ChoiceChange::Pick(i) => speeds[i],
                        ChoiceChange::Step(delta) if client::STANDALONE_ARM => download_step(speeds, st.limit_kbps, delta),
                        ChoiceChange::Step(delta) => step_in(speeds, st.limit_kbps, delta),
                    };
                    d.tv_apply(cx, st);
                });
            }),
        ));
    }
    let (label, note) = if client::STANDALONE_ARM {
        let note = if s.schedule && s.schedule_from == s.schedule_to {
            t!("Equal hours block all new automatic updates.")
        } else {
            t!("Local time. Existing downloads continue. No scheduled wake.")
        };
        (t!("Queue automatic updates only between"), note)
    } else { (t!("Only auto-update games between"), "") };
    out.push(toggle("dl-schedule", label, note, s.schedule, dl(|d| d.schedule = !d.schedule)));
    if s.schedule {
        out.push(choice(
            "dl-from",
            t!("From"),
            "",
            hour(s.schedule_from),
            s.schedule_from == 0,
            s.schedule_from == 23,
            menu_step((0u8..24).map(hour), Some(s.schedule_from as usize), |_, f, _, change| {
                with_downloads(f, |d, cx| {
                    let mut st = d.tv_settings();
                    st.schedule_from = change.index(24, st.schedule_from as usize) as u8;
                    d.tv_apply(cx, st);
                });
            }),
        ));
        out.push(choice(
            "dl-to",
            t!("To"),
            "",
            hour(s.schedule_to),
            s.schedule_to == 0,
            s.schedule_to == 23,
            menu_step((0u8..24).map(hour), Some(s.schedule_to as usize), |_, f, _, change| {
                with_downloads(f, |d, cx| {
                    let mut st = d.tv_settings();
                    st.schedule_to = change.index(24, st.schedule_to as usize) as u8;
                    d.tv_apply(cx, st);
                });
            }),
        ));
    }
    if scope.is_none_or(|view| view.expanded) {
        let conn_idx = CONNECTIONS.iter().position(|x| *x == s.connections).unwrap_or(0);
        out.push(choice(
            if scope.is_some() { "dl-advanced-connections" } else { "dl-connections" },
            t!("Parallel connections"),
            "",
            s.connections.to_string(),
            if client::STANDALONE_ARM { s.connections <= CONNECTIONS[0] } else { conn_idx == 0 },
            if client::STANDALONE_ARM { s.connections >= CONNECTIONS[CONNECTIONS.len() - 1] } else { conn_idx + 1 >= CONNECTIONS.len() },
            menu_step(CONNECTIONS.map(|count| count.to_string()), CONNECTIONS.iter().position(|count| *count == s.connections), |_, f, _, change| {
                with_downloads(f, |d, cx| {
                    let mut st = d.tv_settings();
                    st.connections = match change {
                        ChoiceChange::Pick(i) => CONNECTIONS[i],
                        ChoiceChange::Step(delta) if client::STANDALONE_ARM => download_step(&CONNECTIONS, st.connections, delta),
                        ChoiceChange::Step(delta) => step_in(&CONNECTIONS, st.connections, delta),
                    };
                    d.tv_apply(cx, st);
                });
            }),
        ));
    }
    out.push(toggle(
        "dl-bits",
        t!("Show speeds in bits per second"),
        "",
        s.show_bits,
        dl(|d| d.show_bits = !d.show_bits),
    ));
}

fn append_platform_download_rows(out: &mut Vec<Row>, show_advanced: bool) {
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    out.push(toggle(
        "dl-steam-gameplay",
        t!("Allow downloads during gameplay"),
        t!("Let Steam update other games and download shaders while you play. Off uses less memory."),
        client::gameplay_downloads(),
        act(|_, _, _| {
            client::set_gameplay_downloads(!client::gameplay_downloads());
            client::apply_steam_prefs();
        }),
    ));
    if !show_advanced { return; }
    // Shader pre-caching & Vulkan pre-compilation.
    let locked = client::steam_settings_locked();
    if let Some(precache) = client::steam_setting(client::SteamSetting::ShaderPreCaching) {
        let note = locked
            .map(|why| i18n::tr_dyn(why).to_string())
            .unwrap_or_else(|| t!("Download shaders already compiled for your GPU and driver, so games stutter less.").into());
        out.push(toggle_enabled(
            "dl-shader-precache",
            t!("Enable shader pre-caching"),
            &note,
            precache,
            locked.is_none(),
            act(move |_, _, _| {
                let _ = client::set_steam_setting(client::SteamSetting::ShaderPreCaching, !precache);
            }),
        ));
    } else if !client::STANDALONE_ARM {
        out.push(Row::Info { label: t!("Enable shader pre-caching").into(), value: t!("Unavailable").into() });
    }
    #[cfg(not(windows))]
    {
        let precompile = client::shaders::precompile();
        out.push(toggle(
            "dl-shader-precompile",
            t!("Compile shaders before a game starts"),
            t!("Compile missing Vulkan shaders on launch instead of running Steam's background shader worker."),
            precompile,
            act(move |_, _, _| {
                client::shaders::set_precompile(!precompile);
                client::apply_steam_prefs();
            }),
        ));
        if !precompile
            && let Some(bg) = client::steam_setting(client::SteamSetting::ShaderBackgroundProcessing)
        {
            let note = locked
                .map(|why| i18n::tr_dyn(why).to_string())
                .unwrap_or_else(|| t!("Steam compiles downloaded shaders while it's open and idle.").into());
            out.push(toggle_enabled(
                "dl-shader-bg",
                t!("Allow background processing of Vulkan shaders"),
                &note,
                bg,
                locked.is_none(),
                act(move |_, _, _| {
                    let _ = client::set_steam_setting(client::SteamSetting::ShaderBackgroundProcessing, !bg);
                }),
            ));
        } else if !precompile && !client::STANDALONE_ARM {
            out.push(Row::Info { label: t!("Allow background processing of Vulkan shaders").into(),
                value: t!("Unavailable").into() });
        }
    }
    #[cfg(windows)]
    if let Some(bg) = client::steam_setting(client::SteamSetting::ShaderBackgroundProcessing) {
        let note = locked
            .map(|why| i18n::tr_dyn(why).to_string())
            .unwrap_or_else(|| t!("Steam compiles downloaded shaders while it's open and idle.").into());
        out.push(toggle_enabled(
            "dl-shader-bg",
            t!("Allow background processing of Vulkan shaders"),
            &note,
            bg,
            locked.is_none(),
            act(move |_, _, _| {
                let _ = client::set_steam_setting(client::SteamSetting::ShaderBackgroundProcessing, !bg);
            }),
        ));
    } else if !client::STANDALONE_ARM {
        out.push(Row::Info { label: t!("Allow background processing of Vulkan shaders").into(),
            value: t!("Unavailable").into() });
    }
}

#[cfg(test)]
mod extension_availability_tests {
    use super::*;

    #[test]
    fn ui_w07_downloads_policy_uses_two_choices_and_keeps_exception_navigation() {
        let scope = DownloadScope::next(None, 17, true, 1);
        for auto in [false, true] {
            let rows = assemble_download_rows(auto, None, Some(scope), |_, show_advanced| assert!(!show_advanced));
            assert!(matches!(&rows[0], Row::Choice { key, step, .. } if key == "dl-auto-updates"
                && step.menu.as_ref().is_some_and(|menu| menu.entries.len() == 2 && menu.selected == Some(usize::from(auto)))));
            assert!(matches!(&rows[1], Row::Button { key, .. } if key == "dl-update-exceptions"));
        }
    }

    #[test]
    fn ui_w07_downloads_region_keeps_provider_identity_and_skips_reselect_or_directional_selection() {
        let catalog = native_region_catalog(vec![
            ("41".into(), "Same name".into()), ("42".into(), "Same name".into()),
            ("41".into(), "Duplicate".into()), ("auto".into(), "Duplicate automatic".into()),
            ("".into(), "Missing ID".into()),
        ]);
        assert_eq!(catalog.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["auto", "41", "42"]);
        assert_eq!(new_pick(ChoiceChange::Pick(2), catalog.len(), Some(1)), Some(2));
        for action in [ChoiceChange::Pick(1), ChoiceChange::Pick(3), ChoiceChange::Step(1)] {
            assert_eq!(new_pick(action, catalog.len(), Some(1)), None);
        }
        let scope = DownloadScope::next(None, 17, true, 1);
        let row = native_region_row("old".into(), catalog, scope);
        assert!(matches!(row, Row::Choice { step, .. } if step.menu.as_ref().is_some_and(|menu|
            menu.selected.is_none() && menu.entries.len() == 3)));
    }

    #[test]
    fn ui_w07_downloads_scope_changes_invalidate_options_and_foldout() {
        let mut first = DownloadScope::next(None, 17, true, 1);
        first.expanded = true;
        assert!(DownloadScope::next(Some(first), 17, true, 1).expanded);
        let replaced = DownloadScope::next(Some(first), 17, true, 2);
        assert!(!replaced.expanded && replaced.epoch != first.epoch);
        let other = DownloadScope::next(Some(first), 18, true, 3);
        assert!(!other.expanded);
        assert_ne!(first.key("41"), other.key("41"));
        let offline = DownloadScope::next(Some(other), 18, false, 0);
        assert_ne!(other.key("41"), offline.key("41"));
    }

    #[test]
    fn missing_downloads_keeps_independent_actions_without_inventing_extension_settings() {
        for auto in [false, true] {
            let rows = assemble_download_rows(auto, None, None, |out, _| {
                out.push(toggle("independent-platform-pref", "fixture", "", true, act(|_, _, _| {})));
            });
            assert!(matches!(&rows[0], Row::Toggle { key, enabled: true, on, .. } if key == "dl-auto-updates" && *on == auto));
            assert!(matches!(&rows[1], Row::Info { value, .. } if value == t!("The downloads extension is unavailable. Its settings cannot be changed.")));
            assert!(rows[2..rows.len()-1].iter().all(|row| matches!(row, Row::Info { value, .. } if value == t!("Unavailable"))));
            assert!(matches!(rows.last(), Some(Row::Toggle { key, enabled: true, .. }) if key == "independent-platform-pref"));
        }
    }

    #[test]
    fn missing_region_status_disables_only_region_selection_and_preserves_saved_id() {
        let settings = DownloadSettings { region: "fixture-7".into(), ..Default::default() };
        let no_regions = assemble_download_rows(true, Some((settings.clone(), vec![])), None, |_, _| {});
        assert!(no_regions.iter().any(|r| matches!(r, Row::Info { label, value } if label == t!("Download region")
            && value.contains("fixture-7") && value.contains(t!("Region list unavailable.")))));
        assert!(!no_regions.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "dl-region")));
        assert!(no_regions.iter().any(|r| matches!(r, Row::Toggle { key, enabled: true, .. } if key == "dl-limit-bw")));
        let ready = assemble_download_rows(true, Some((settings, vec![("fixture-7".into(), "Fixture".into())])), None, |_, _| {});
        assert!(ready.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "dl-region")));
    }
}

use crate::bigpicture::manage::{drive_option, disambiguate_drive_labels};

#[test]
fn volume_caption_does_not_replace_the_persisted_library_key() {
    let path = std::path::Path::new("/run/media/armada/EG8Y7/SteamLibrary");
    let locale = hardware_info::DisplayLocale::current();
    let (key, sd) = drive_option(path, None, hardware_info::StorageKind::MicroSd, locale);
    assert_eq!(key, path.display().to_string());
    assert!(sd.starts_with("EG8Y7 · ") && !sd.contains("SteamLibrary"));
    let (_, internal) = drive_option(path, None, hardware_info::StorageKind::InternalStorage, locale);
    assert_eq!(internal, hardware_info::StorageKind::InternalStorage.label(locale));
}

pub(super) fn storage_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    if !bp.settings.storage_prefs_loaded {
        bp.settings.storage_prefs_loaded = true;
        bp.settings.storage_prefs = load_storage_prefs_from_disk();
    }
    if let Some(rx) = &bp.settings.storage_rx {
        match rx.try_recv() {
            Ok((entries, cache_size)) => {
                bp.settings.storage_cache = Some((Instant::now(), entries, cache_size));
                bp.settings.storage_rx = None;
                bp.settings.cache_clearing = false;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                bp.settings.storage_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    let current = storage_summaries(f);
    let need_refresh = bp.settings.storage_cache.as_ref().is_none_or(|(at, entries, _)| {
        at.elapsed() > Duration::from_secs(15)
            || entries.len() != current.len()
            || entries
                .iter()
                .zip(&current)
                .any(|(entry, (path, summary))| entry.path != *path || entry.summary != *summary)
    });
    if need_refresh && bp.settings.storage_rx.is_none() {
        bp.settings.storage_rx = Some(start_storage_probe(f, ctx.clone(), current));
    }
    let (entries, cache_size) = bp
        .settings
        .storage_cache
        .as_ref()
        .map(|(_, e, c)| (e.clone(), *c))
        .unwrap_or_default();

    let mut out = Vec::new();
    if entries.is_empty() {
        out.push(Row::Info {
            label: t!("Library folders").into(),
            value: t!("None found").into(),
        });
    } else {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let installed_games = &f.app.local.installations;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let installed_games = &f.app.local.games;

        let locale = hardware_info::DisplayLocale::current();
        if entries.len() > 1 {
            let mut options: Vec<_> = entries.iter().map(|e| drive_option(
                &e.path, e.verified_removable_mount.as_deref(), e.mount_summary.kind, locale,
            )).collect();
            disambiguate_drive_labels(&mut options);
            let lib_paths: Vec<_> = options.iter().map(|(path, _)| path.clone()).collect();
            let cur_def = bp
                .settings
                .storage_prefs
                .default_library_path
                .as_deref()
                .and_then(|p| lib_paths.iter().position(|x| x == p))
                .unwrap_or(0);
            let cur_label = options[cur_def].1.clone();
            let count = lib_paths.len();
            out.push(choice(
                "storage-default-drive",
                t!("Default install drive"),
                t!("Preferred Aurora library folder for new game installations."),
                cur_label,
                cur_def == 0,
                cur_def + 1 >= count,
                keyed_menu_step(options, Some(cur_def), move |bp, f, _, change| {
                    let next = change.index(lib_paths.len(), cur_def);
                    bp.settings.storage_prefs.default_library_path =
                        Some(lib_paths[next].clone());
                    report_settings_save("storage", save_storage_prefs_to_disk(&bp.settings.storage_prefs),
                        |action| f.actions.push(action));
                }),
            ));
        }

        let usable_cache = usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now());
        let details_receipt = if bp.is_steam_skin() {
            usable_cache.map(|(receipt, _)| receipt)
        } else { None };
        for (drive_idx, entry) in entries.iter().enumerate() {
            let bd = &entry.breakdown;
            let drive_id = format!("drive-{drive_idx}");
            let drive_label = entry.mount_summary.kind.label(locale);
            let drive_games: Vec<local::storage_ops::GameStorageEntry> = installed_games
                .iter()
                .filter(|g| g.library == entry.path)
                .map(|g| {
                    let pg = entry.per_game.get(&g.app_id).copied().unwrap_or_default();
                    local::storage_ops::GameStorageEntry {
                        app_id: g.app_id,
                        name: g.name.clone(),
                        drive_id: drive_id.clone(),
                        base_bytes: g.size_on_disk,
                        shader_cache_bytes: pg.shader_cache_bytes,
                        compatdata_bytes: pg.compatdata_bytes,
                        workshop_bytes: pg.workshop_bytes,
                        dlc_bytes: 0,
                    }
                })
                .collect();
            let drive_kind = match entry.mount_summary.kind {
                hardware_info::StorageKind::InternalStorage => {
                    local::storage_ops::StorageDriveKind::InternalUfsNvme
                }
                hardware_info::StorageKind::MicroSd => {
                    local::storage_ops::StorageDriveKind::MicroSd
                }
                hardware_info::StorageKind::ExternalUsb => {
                    local::storage_ops::StorageDriveKind::ExternalUsb
                }
            };
            let drive_info = local::storage_ops::StorageDriveInfo {
                id: drive_id.clone(),
                label: entry.path.display().to_string(),
                mount_point: entry.path.clone(),
                kind: drive_kind,
                total_bytes: entry.mount_summary.total_bytes.max(bd.total_accounted_bytes()),
                available_bytes: entry.free_bytes.unwrap_or(0),
                writable: true,
                mounted: true,
                filesystem: entry.mount_summary.filesystem.clone(),
            };
            let ops_summary = local::storage_ops::DriveStorageSummary::compute(&drive_info, &drive_games);
            let usage_pct = (ops_summary.usage_fraction() * 100.0).round() as u32;
            let segments = vec![
                (bd.category_fraction(bd.games_bytes), Color32::from_rgb(0x1a, 0x9f, 0xff)),
                (bd.category_fraction(bd.shader_cache_bytes), Color32::from_rgb(0xe5, 0xa9, 0x3c)),
                (bd.category_fraction(bd.compat_prefixes_bytes), Color32::from_rgb(0x8c, 0x6c, 0xf0)),
                (bd.category_fraction(bd.soundtracks_bytes), Color32::from_rgb(0x34, 0xc9, 0xa8)),
            ];
            let breakdown_detail = format!(
                "{} · {} ({usage_pct}%) · {} {} / {} {} / {} {}",
                format_storage_detail(entry.summary, entry.free_bytes),
                t!("Storage breakdown"),
                t!("Games"),
                ui::bytes(bd.games_bytes),
                t!("Shader cache"),
                ui::bytes(bd.shader_cache_bytes),
                t!("Compatdata"),
                ui::bytes(bd.compat_prefixes_bytes),
            );
            out.push(Row::StorageBar {
                label: entry.path.display().to_string(),
                detail: breakdown_detail,
                segments,
            });
            if let Some(receipt) = details_receipt {
                out.push(storage_details_entry_row(receipt, entry, drive_label));
            }
            out.push(Row::Info {
                label: format!("{} · {drive_label}", t!("Shader cache")),
                value: ui::bytes(bd.shader_cache_bytes),
            });
            out.push(Row::Info {
                label: format!("{} · {drive_label}", t!("Drive health")),
                value: entry.mount_summary.format_drive_health_badge(locale),
            });
            if entry.orphaned.total_bytes() > 0 {
                out.push(Row::Info {
                    label: format!("{} · {drive_label}", t!("Orphaned shader & compatdata")),
                    value: format!(
                        "{} ({})",
                        ui::bytes(entry.orphaned.total_bytes()),
                        entry.orphaned.total_dirs(),
                    ),
                });
            }
            if drive_kind.is_removable()
                && let Some(mount_point) = entry.verified_removable_mount.clone()
            {
                let eject_drive_id = drive_id.clone();
                let eject_label = format!("{drive_label} ({})", mount_point.display());
                out.push(Row::Button {
                    key: format!("storage-eject-{drive_idx}"),
                    icon: icons::DRIVES,
                    label: format!("{} · {drive_label}", t!("Eject removable drive")),
                    danger: true,
                    checked: false,
                    act: act(move |bp, _, _| {
                        bp.settings.eject_confirm = Some(EjectConfirmState {
                            drive_id: eject_drive_id.clone(),
                            drive_label: eject_label.clone(),
                            mount_point: mount_point.clone(),
                            kind: drive_kind,
                            focus_confirm: false,
                            error: None,
                        });
                    }),
                });
            }
        }

        // Use one published snapshot for the entire app-level rank.
        // Never join newer live installations to an older drive measurement.
        if let Some((_, observed_entries)) = usable_cache {
            out.extend(if bp.is_steam_skin() {
                ranked_storage_rows(observed_entries, true)
            } else { storage_top_app_rows(observed_entries) });
        } else {
            out.push(Row::Info {
                label: t!("Installed games by storage").into(),
                value: t!("Waiting for current library totals").into(),
            });
        }
    }
    out.push(Row::Info {
        label: t!("Picture cache").into(),
        value: if bp.settings.cache_clearing {
            t!("Clearing…").into()
        } else {
            ui::bytes(cache_size)
        },
    });
    out.push(Row::Button {
        key: "storage-clear-cache".into(),
        icon: icons::TRASH,
        label: t!("Clear picture cache").into(),
        danger: false,
        checked: false,
        act: act(|bp, f, ctx| {
            // P-P1-4: Drop GPU image references on UI thread and clear disk cache off-thread.
            ctx.forget_all_images();
            bp.settings.cache_clearing = true;
            bp.settings.storage_cache = None;
            bp.settings.storage_rx = None;
            let wake = ctx.clone();
            f.app._rt.spawn_blocking(move || {
                let d = crate::image_cache::dir();
                let _ = std::fs::remove_dir_all(&d);
                let _ = std::fs::create_dir_all(&d);
                wake.request_repaint_of(egui::ViewportId::ROOT);
            });
            f.actions.push(Action::Toast(t!("Picture cache cleared").into()));
        }),
    });
    out.push(Row::Button {
        key: "storage-refresh".into(),
        icon: icons::REFRESH,
        label: t!("Refresh storage info").into(),
        danger: false,
        checked: false,
        act: act(|bp, f, _| {
            bp.settings.storage_cache = None;
            f.actions.push(Action::ReloadLocal);
        }),
    });
    append_add_library_rows(&mut out, ctx, &f.app.local.libraries);
    out.push(Row::Button {
        key: "storage-desktop".into(),
        icon: icons::FOLDER,
        label: t!("Add library folder or restore backup (desktop)").into(),
        danger: false,
        checked: false,
        act: act(|bp, f, ctx| {
            bp.leave(ctx);
            f.actions.push(Action::Navigate { page: "settings".into(), arg: None });
        }),
    });
    out
}

pub(super) fn with_downloads<R>(f: &mut Frame, g: impl FnOnce(&mut Downloads, &mut extensions::Ctx) -> R) -> Option<R> {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state,
        local: &app.local,
        theme: &app.prefs.theme,
        zoom: app.prefs.zoom,
        client: &app.client,
        actions: &mut *f.actions,
    };
    app.registry.with_ext::<Downloads, R>("downloads", env, g)
}

/// Change the download settings (the Downloads page applies them).
pub(super) fn dl(change: impl FnOnce(&mut DownloadSettings) + 'static) -> Act {
    act(move |_, f, _| {
        with_downloads(f, |d, cx| {
            let mut s = d.tv_settings();
            change(&mut s);
            d.tv_apply(cx, s);
        });
    })
}

pub(super) fn load_storage_prefs_from_disk() -> StorageUiPrefs {
    let path = client::store::config_dir().join(STORAGE_PREFS_FILENAME);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<StorageUiPrefs>(&raw).ok())
        .unwrap_or_default()
}

fn save_storage_prefs_to_path(path: &std::path::Path, prefs: &StorageUiPrefs) -> std::io::Result<()> {
    save_settings_json(path, serde_json::to_string_pretty(prefs))
}

pub(super) fn save_storage_prefs_to_disk(prefs: &StorageUiPrefs) -> std::io::Result<()> {
    save_storage_prefs_to_path(&client::store::config_dir().join(STORAGE_PREFS_FILENAME), prefs)
}

#[test]
fn default_drive_save_failure_warns_without_changing_session_drive() {
    let prefs = StorageUiPrefs { default_library_path: Some("selected-library".into()) };
    super::system::check_settings_save_receipt("storage", |p| save_storage_prefs_to_path(p, &prefs), |json| {
        let saved: StorageUiPrefs = serde_json::from_str(json).unwrap();
        assert_eq!(saved.default_library_path, prefs.default_library_path);
    });
    assert_eq!(prefs.default_library_path.as_deref(), Some("selected-library"));
}

pub(super) fn summarize_libraries(
    libraries: &[PathBuf],
    copies: &[model::InstalledGame],
    is_soundtrack: impl Fn(&model::InstalledGame) -> bool,
) -> Vec<(PathBuf, local::ContentSummary)> {
    libraries
        .iter()
        .map(|lib| {
            let summary = local::summarize_installed_with(
                copies.iter().filter(|g| &g.library == lib),
                &is_soundtrack,
            );
            (lib.clone(), summary)
        })
        .collect()
}

pub(super) fn storage_summaries(f: &Frame) -> Vec<(PathBuf, local::ContentSummary)> {
    // An app can have a real copy on each drive. The library grid has
    // already collapsed those copies to one tile.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let copies = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let copies = &f.app.local.games;
    summarize_libraries(&f.app.local.libraries, copies, |game| {
        crate::builtin::is_soundtrack_app(&f.app.state, &f.app.local, game.app_id)
    })
}

pub(super) fn format_storage_detail(summary: local::ContentSummary, free_bytes: Option<u64>) -> String {
    let size = ui::bytes(summary.bytes());
    let installed = if summary.soundtracks == 0 {
        t!("{n} games · {size}", n = summary.games, size = size)
    } else {
        t!(
            "{n} games · {m} soundtracks · {size}",
            n = summary.games,
            m = summary.soundtracks,
            size = size
        )
    };
    let free_text = free_bytes
        .map(|b| t!("{free} free", free = ui::bytes(b)))
        .unwrap_or_else(|| "—".into());
    format!("{installed} · {free_text}")
}

pub(super) fn start_storage_probe(
    f: &Frame,
    ctx: egui::Context,
    summaries: Vec<(PathBuf, local::ContentSummary)>,
) -> std::sync::mpsc::Receiver<(Vec<StorageEntry>, u64)> {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let installed = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let installed = &f.app.local.games;
    let installed_by_lib: Vec<_> = installed.iter().map(|g| {
        (g.library.clone(), storage_details::CachedCopy {
            app_id: g.app_id,
            name: g.name.clone(),
            base_bytes: g.size_on_disk,
            install_dir: g.install_dir.clone(),
        })
    }).collect();

    f.app._rt.spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        let proc_mounts = std::fs::read_to_string("/proc/mounts").ok();
        #[cfg(not(target_os = "linux"))]
        let proc_mounts: Option<String> = None;

        // Keep mounted-volume enumeration and free-space queries out of the render loop.
        let roots: Vec<_> = summaries.iter().map(|(path, _)| path.clone()).collect();
        let candidates = local::discover_writable_library_candidates(&roots);
        ctx.data_mut(|d| d.insert_temp(Id::unique(LIBRARY_CANDIDATES),
            std::sync::Arc::new(CandidateSnapshot { roots, candidates })));

        let entries = summaries
            .into_iter()
            .map(|(path, summary)| {
                let cached_copies: Vec<_> = installed_by_lib.iter()
                    .filter(|(lib, _)| *lib == path)
                    .map(|(_, copy)| copy.clone())
                    .collect();
                let app_ids: Vec<_> = cached_copies.iter().map(|copy| copy.app_id).collect();
                let detailed =
                    local::storage_breakdown::library_detailed_storage(&path, &app_ids);
                let breakdown = detailed.breakdown;
                let free_bytes = breakdown
                    .free_space_bytes
                    .or_else(|| local::manage::available_space(&path));
                let total_bytes = fs4::total_space(&path)
                    .ok()
                    .filter(|&b| b > 0)
                    .unwrap_or_else(|| breakdown.total_accounted_bytes());
                let kind = hardware_info::classify_storage_kind(&path);
                let filesystem = proc_mounts
                    .as_deref()
                    .and_then(|mounts| hardware_info::parse_proc_mounts_fs(mounts, &path))
                    .unwrap_or_default();
                let verified_removable_mount = proc_mounts
                    .as_deref()
                    .and_then(|mounts| {
                        local::storage_ops::find_verified_removable_mount_in_proc_mounts(
                            mounts, &path,
                        )
                    })
                    .filter(|mp| {
                        std::fs::symlink_metadata(mp)
                            .is_ok_and(|m| !m.file_type().is_symlink())
                    });
                let mount_summary = hardware_info::StorageMountSummary {
                    label: path.display().to_string(),
                    mount_point: path.display().to_string(),
                    kind,
                    total_bytes,
                    available_bytes: free_bytes.unwrap_or(0),
                    filesystem,
                };
                StorageEntry {
                    free_bytes,
                    path,
                    summary,
                    breakdown,
                    per_game: detailed.per_game,
                    cached_copies,
                    orphaned: detailed.orphaned,
                    mount_summary,
                    verified_removable_mount,
                }
            })
            .collect();
        let cache = crate::image_cache::size();
        let _ = tx.send((entries, cache));
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    rx
}

const LIBRARY_CANDIDATES: &str = "bp-storage-library-candidates";
const LIBRARY_SELECTION: &str = "bp-storage-library-selection";
const LIBRARY_REVIEW: &str = "bp-storage-library-review";
const ADD_LIBRARY: &str = "storage-add-aurora-library";

#[derive(Clone)]
struct LibraryReview {
    candidate: local::LibraryCandidate,
    visit: f64,
}

struct CandidateSnapshot {
    roots: Vec<PathBuf>,
    candidates: Vec<local::LibraryCandidate>,
}

fn append_add_library_rows(out: &mut Vec<Row>, ctx: &egui::Context, roots: &[PathBuf]) {
    let cached = ctx.data(|d| d.get_temp::<std::sync::Arc<CandidateSnapshot>>(Id::unique(LIBRARY_CANDIDATES)));
    let Some(snapshot) = cached.filter(|snapshot| snapshot.roots == roots) else {
        out.push(Row::Info { label: t!("Add Aurora game library").into(), value: t!("Checking available volumes...").into() });
        return;
    };
    let candidates = &snapshot.candidates;
    if candidates.is_empty() {
        out.push(Row::Info { label: t!("Add Aurora game library").into(),
            value: t!("No new writable volume is available.").into() });
        return;
    }
    let key = Id::unique(LIBRARY_SELECTION);
    let selection = ctx.data(|d| d.get_temp::<PathBuf>(key));
    let index = candidates.iter().position(|c| selection.as_ref() == Some(&c.path)).unwrap_or(0);
    let selected = candidates[index].clone();
    let label = |c: &local::LibraryCandidate| format!("{} ({})", c.path.display(),
        t!("{free} free", free = ui::bytes(c.available_bytes)));
    let entries: Vec<_> = candidates.iter().map(|c| (c.path.display().to_string(), label(c))).collect();
    let paths: Vec<_> = candidates.iter().map(|c| c.path.clone()).collect();
    out.push(choice("storage-aurora-volume", t!("Target volume"), "", label(&selected),
        index == 0, index + 1 == paths.len(), keyed_menu_step(entries, Some(index), move |_, _, ctx, change| {
            let i = change.index(paths.len(), index);
            ctx.data_mut(|d| d.insert_temp(key, paths[i].clone()));
        })));
    out.push(action_row(ADD_LIBRARY, icons::FOLDER, t!("Add Aurora game library"), act(move |bp, _, ctx| {
        ctx.data_mut(|d| d.insert_temp(Id::unique(LIBRARY_REVIEW), LibraryReview { candidate: selected, visit: bp.page_since }));
        focus_library_review_cancel(bp);
        ctx.request_repaint();
    })));
}

fn review_cancel_id() -> Id { Id::unique("bp-add-library-cancel") }
fn review_add_id() -> Id { Id::unique("bp-add-library-confirm") }
fn add_library_row_id() -> Id { Id::unique(("bp-set-row", STORAGE, ADD_LIBRARY)) }

fn focus_library_review_cancel(bp: &mut BigPicture) {
    let id = review_cancel_id();
    bp.focus.redirect_direction(id);
    bp.settings.last_focus = Some(id);
    bp.preferred = Some(id);
}

fn library_review_owns_focus(bp: &BigPicture) -> bool {
    matches!(bp.page(), Page::Settings) && bp.settings.section == STORAGE
        && [bp.settings.last_focus, bp.focus.current].into_iter().flatten()
            .any(|id| id == review_cancel_id() || id == review_add_id())
}

fn dismiss_library_review(bp: &mut BigPicture) -> bool {
    if !library_review_owns_focus(bp) { return false; }
    let origin = add_library_row_id();
    bp.focus.redirect_direction(origin);
    bp.settings.last_focus = Some(origin);
    bp.settings.rows_paused = Some(origin);
    bp.preferred = Some(origin);
    true
}

enum ReviewResult {
    Waiting,
    Cancelled,
    Submitted(std::io::Result<()>),
}

fn review_choice(cancel: bool, add: bool, submit: impl FnOnce() -> std::io::Result<()>) -> ReviewResult {
    if cancel { ReviewResult::Cancelled }
    else if add { ReviewResult::Submitted(submit()) }
    else { ReviewResult::Waiting }
}

fn show_add_library_review(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, steam_skin: bool) -> bool {
    let key = Id::unique(LIBRARY_REVIEW);
    let Some(review) = ui.ctx().data(|d| d.get_temp::<LibraryReview>(key)) else { return false };
    if review.visit != bp.page_since || !library_review_owns_focus(bp) {
        // Direct B already restored the original row, or the visit ended. Never replay this review.
        ui.ctx().data_mut(|d| d.remove::<LibraryReview>(key));
        return false;
    }
    let candidate = review.candidate;
    let cancel_id = review_cancel_id();
    let add_id = review_add_id();
    if ![Some(cancel_id), Some(add_id)].contains(&bp.focus.current) { focus_library_review_cancel(bp); }
    bp.preferred = Some(cancel_id);

    let s = f.s;
    let bounds = f.view.intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(bounds);
    let bg = if steam_skin { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let fg = if steam_skin { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    let inset = (24.0 * s).min(bounds.width() * 0.06);
    let width = (bounds.width() - 2.0 * inset).clamp(1.0, 680.0 * s);
    let card = Rect::from_center_size(bounds.center(), vec2(width, (350.0 * s).min(bounds.height())));
    let radius = paint::radius(6.0 * s);
    p.rect_filled(bounds, CornerRadius::ZERO, Color32::from_black_alpha(180));
    p.rect_filled(card, radius, bg);
    let text_width = (card.width() - 2.0 * inset).max(1.0);
    let mut top = card.top() + inset;
    let free = t!("{free} free", free = ui::bytes(candidate.available_bytes));
    let lines = [
        (t!("Add Aurora game library"), w::font_bold(24.0 * s)),
        (candidate.path.to_str().unwrap_or(""), w::font(20.0 * s)),
        (free.as_str(), w::font(18.0 * s)),
        (t!("Only Aurora's local library list will be updated. Steam files will not be changed."), w::font(18.0 * s)),
    ];
    let h = (50.0 * s).min(card.height() * 0.25);
    let y = card.bottom() - inset - h;
    let text_clip = Rect::from_min_max(card.min, pos2(card.right(), y - 4.0 * s));
    let body_painter = p.with_clip_rect(text_clip.intersect(bounds));
    for (line, font) in lines {
        let shape = layout_wrapped(&body_painter, line, font, fg, text_width, usize::MAX);
        let height = shape.size().y;
        body_painter.galley(pos2(card.left() + inset, top), shape, fg);
        top += height + 4.0 * s;
    }
    // Do not let A commit an unreadable target on an unusually small viewport.
    let can_confirm = top <= y;
    let half = (text_width * 0.5 - 5.0 * s).max(1.0);
    let mut button = |id, x, label| {
        let rect = Rect::from_min_size(pos2(x, y), vec2(half, h));
        let hit = bp.focus.item(ui, id, rect, bounds, Place::Bar);
        p.rect_filled(rect, radius, if hit.focused { f.t.accent } else { f.t.surface_hover });
        p.text(rect.center(), Align2::CENTER_CENTER, label, w::font_semibold(18.0 * s),
            if hit.focused { f.t.on_accent } else { fg });
        hit.activated
    };
    let cancelled = button(cancel_id, card.left() + inset, t!("Cancel"));
    let add = can_confirm && button(add_id, card.right() - inset - half, t!("Add library"));
    bp.settings.last_focus = bp.focus.current;
    let decision = review_choice(cancelled || ui.input(|i| i.key_pressed(egui::Key::Escape)), add, || {
        candidate.add_aurora_library_isolated()
    });
    match decision {
        ReviewResult::Waiting => return true,
        ReviewResult::Cancelled => {}
        ReviewResult::Submitted(Ok(())) => {
            bp.settings.storage_cache = None;
            ui.ctx().data_mut(|d| d.remove::<std::sync::Arc<CandidateSnapshot>>(Id::unique(LIBRARY_CANDIDATES)));
            f.actions.push(Action::ReloadLocal);
            f.actions.push(Action::Toast(t!("Aurora game library added.").into()));
        }
        ReviewResult::Submitted(Err(e)) => {
            f.actions.push(Action::Toast(format!("{}: {e}", t!("Could not add Aurora game library"))));
        }
    }
    dismiss_library_review(bp);
    ui.ctx().data_mut(|d| d.remove::<LibraryReview>(key));
    true
}

#[cfg(test)]
mod add_library_flow_tests {
    use super::*;

    #[test]
    fn review_defaults_to_cancel_and_controller_back_restores_the_add_row() {
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Settings);
        bp.settings.open_at(STORAGE);
        focus_library_review_cancel(&mut bp);
        assert_eq!(bp.focus.current, Some(review_cancel_id()));
        assert_eq!(bp.preferred, Some(review_cancel_id()));
        // Real settings B routing must claim this press before any page pop.
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(bp.focus.current, Some(add_library_row_id()));
        assert_eq!(bp.page(), Page::Settings);
        assert!(!library_review_owns_focus(&bp));
    }

    #[test]
    fn idle_or_cancel_never_enters_the_disk_write_branch() {
        let fail = || -> std::io::Result<()> { panic!("unexpected library write") };
        assert!(matches!(review_choice(false, false, fail), ReviewResult::Waiting));
        assert!(matches!(review_choice(true, false, fail), ReviewResult::Cancelled));
        assert!(matches!(review_choice(true, true, fail), ReviewResult::Cancelled));
        let mut submitted = 0;
        assert!(matches!(review_choice(false, true, || { submitted += 1; Ok(()) }), ReviewResult::Submitted(Ok(()))));
        assert_eq!(submitted, 1);
    }

    #[test]
    fn no_candidate_is_read_only_in_both_skins() {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique(LIBRARY_CANDIDATES),
            std::sync::Arc::new(CandidateSnapshot { roots: Vec::new(), candidates: Vec::new() })));
        let mut rows = Vec::new();
        append_add_library_rows(&mut rows, &ctx, &[]);
        assert!(matches!(&rows[..], [Row::Info { value, .. }] if value == t!("No new writable volume is available.")));
    }
}

pub(super) fn show_eject_confirm_modal(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    steam_skin: bool,
) -> bool {
    if show_add_library_review(bp, ui, f, steam_skin) { return true; }
    let Some(mut modal) = bp.settings.eject_confirm.take() else {
        return false;
    };
    let s = f.s;
    let screen = ui.ctx().content_rect();
    let p = ui.painter().clone();
    p.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(175));

    let card_w = (540.0 * s).min(screen.width() - 48.0 * s);
    let card_h = (250.0 * s).min(screen.height() - 48.0 * s);
    let card = Rect::from_center_size(screen.center(), vec2(card_w, card_h));
    let bg = if steam_skin { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let text_col = if steam_skin { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    let dim_col = if steam_skin { steam_skin_settings::COLOR_TEXT_SECONDARY } else { f.t.text_dim };
    let radius = if steam_skin { CornerRadius::same(4) } else { paint::radius(14.0 * s) };
    p.rect_filled(card, radius, bg);
    p.rect_stroke(card, radius, egui::Stroke::new(1.5, f.t.border), egui::StrokeKind::Inside);

    let title_pos = pos2(card.left() + 28.0 * s, card.top() + 24.0 * s);
    paint::line(
        &p,
        title_pos,
        Align2::LEFT_TOP,
        t!("Eject removable drive"),
        w::font_bold(24.0 * s),
        text_col,
        card.width() - 56.0 * s,
    );
    let body = modal.error.as_deref().unwrap_or(modal.drive_label.as_str());
    let body_col = if modal.error.is_some() { f.t.danger } else { dim_col };
    paint::line(
        &p,
        pos2(card.left() + 28.0 * s, card.top() + 72.0 * s),
        Align2::LEFT_TOP,
        body,
        w::font(19.0 * s),
        body_col,
        card.width() - 56.0 * s,
    );

    let btn_w = (card.width() - 72.0 * s) * 0.5;
    let btn_h = 54.0 * s;
    let btn_y = card.bottom() - btn_h - 24.0 * s;
    let cancel_rect = Rect::from_min_size(pos2(card.left() + 28.0 * s, btn_y), vec2(btn_w, btn_h));
    let confirm_rect = Rect::from_min_size(pos2(cancel_rect.right() + 16.0 * s, btn_y), vec2(btn_w, btn_h));

    let cancel_id = Id::unique("bp-set-eject-cancel");
    let confirm_id = Id::unique("bp-set-eject-confirm");
    if bp.focus.current != Some(cancel_id) && bp.focus.current != Some(confirm_id) {
        bp.focus.current = Some(if modal.focus_confirm { confirm_id } else { cancel_id });
    }
    bp.preferred = Some(cancel_id);

    let cancel_hit = bp.focus.item(ui, cancel_id, cancel_rect, screen, Place::Bar);
    let confirm_hit = bp.focus.item(ui, confirm_id, confirm_rect, screen, Place::Bar);
    modal.focus_confirm = confirm_hit.focused;

    let cancel_fill = if cancel_hit.focused { f.t.accent } else { f.t.surface_hover };
    let confirm_fill = if confirm_hit.focused { f.t.danger } else { f.t.surface_hover };
    p.rect_filled(cancel_rect, radius, cancel_fill);
    p.rect_filled(confirm_rect, radius, confirm_fill);
    p.text(
        cancel_rect.center(),
        Align2::CENTER_CENTER,
        t!("Cancel"),
        w::font_semibold(20.0 * s),
        if cancel_hit.focused { f.t.on_accent } else { text_col },
    );
    p.text(
        confirm_rect.center(),
        Align2::CENTER_CENTER,
        t!("Eject"),
        w::font_semibold(20.0 * s),
        if confirm_hit.focused { Color32::WHITE } else { f.t.danger },
    );

    let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
    if esc || cancel_hit.activated {
        return true;
    }
    if confirm_hit.activated {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let installed_games = &f.app.local.installations;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let installed_games = &f.app.local.games;

        let running_on_drive: Vec<u32> = f
            .app
            .state
            .playing
            .into_iter()
            .filter(|&app_id| {
                installed_games
                    .iter()
                    .any(|g| g.app_id == app_id && g.library.starts_with(&modal.mount_point))
            })
            .collect();
        let active_dl = active_download_id(&f.app.state);
        #[cfg(target_os = "linux")]
        let proc_mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        #[cfg(not(target_os = "linux"))]
        let proc_mounts = String::new();
        let is_symlink = std::fs::symlink_metadata(&modal.mount_point)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true);
        let drive_info = local::storage_ops::StorageDriveInfo {
            id: modal.drive_id.clone(),
            label: modal.drive_label.clone(),
            mount_point: modal.mount_point.clone(),
            kind: modal.kind,
            total_bytes: 0,
            available_bytes: 0,
            writable: true,
            mounted: true,
            filesystem: String::new(),
        };
        match local::storage_ops::plan_removable_drive_eject(
            &drive_info,
            &proc_mounts,
            &running_on_drive,
            active_dl,
            true,
            is_symlink,
        ) {
            Ok(plan) => {
                #[cfg(target_os = "linux")]
                {
                    let ctx_wake = ui.ctx().clone();
                    let argv = plan.argv;
                    f.app._rt.spawn_blocking(move || {
                        if let Some((prog, args)) = argv.split_first() {
                            let _ = std::process::Command::new(prog).args(args).status();
                        }
                        ctx_wake.request_repaint_of(egui::ViewportId::ROOT);
                    });
                }
                #[cfg(not(target_os = "linux"))]
                let _ = plan;
                bp.settings.storage_cache = None;
                f.actions.push(Action::ReloadLocal);
                f.actions.push(Action::Toast(t!("Removable drive ejected").into()));
                return true;
            }
            Err(err) => {
                modal.error = Some(err.to_string());
                modal.focus_confirm = false;
                bp.focus.current = Some(cancel_id);
            }
        }
    }
    bp.settings.eject_confirm = Some(modal);
    true
}

pub(super) fn usable_storage_cache<'a>(
    settings: &'a SettingsState, current_roots: &[PathBuf], now: Instant,
) -> Option<(Instant, &'a [StorageEntry])> {
    if settings.storage_rx.is_some() || settings.cache_clearing {
        return None;
    }
    let (receipt, entries, _) = settings.storage_cache.as_ref()?;
    if now.checked_duration_since(*receipt).is_none_or(|age| age > STORAGE_DETAILS_MAX_AGE)
        || entries.len() != current_roots.len()
        || !entries.iter().all(|entry| current_roots.iter().filter(|root| **root == entry.path).count() == 1)
        || !current_roots.iter().all(|root| entries.iter().filter(|entry| entry.path == *root).count() == 1)
    {
        return None;
    }
    Some((*receipt, entries))
}

pub(super) fn storage_entry_root(entry: &StorageEntry) -> &std::path::Path {
    entry.path.as_path()
}

pub(super) fn storage_top_app_rows(entries: &[StorageEntry]) -> Vec<Row> {
    ranked_storage_rows(entries, false)
}

fn ranked_storage_rows(entries: &[StorageEntry], steam: bool) -> Vec<Row> {
    storage_top_apps::project(entries).into_iter().map(|app| {
        let heading = storage_top_apps::rank_heading(app.name, &ui::bytes(app.measured_bytes()),
            t!("Recorded across libraries").as_ref(), steam);
        let mut aux = Vec::new();
        for (label, bytes) in [
            (t!("Shader cache"), app.shader_cache_bytes),
            (t!("Compatdata"), app.compatdata_bytes),
            (t!("Workshop"), app.workshop_bytes),
        ] {
            if bytes > 0 {
                aux.push(format!("{label} {}", ui::bytes(bytes)));
            }
        }
        let aux = if aux.is_empty() { String::new() } else { format!(" · {}", aux.join(" / ")) };
        Row::Button {
            key: storage_top_apps::row_key(app.app_id),
            icon: icons::DRIVES,
            label: format!(
                "{} · {}: {}{} ({} / {})",
                heading,
                t!("Copies"),
                app.copy_count,
                aux,
                t!("Manage"),
                t!("Move"),
            ),
            danger: false,
            checked: false,
            act: Act::ManageStorageApp(app.app_id),
        }
    }).collect()
}

pub(super) fn open_storage_top_app_with(
    bp: &mut BigPicture, id: model::AppId, now: f64, clear_old_visit: impl FnOnce(&mut BigPicture),
) -> bool {
    if id == 0 || bp.page() != Page::Settings || bp.settings.section != STORAGE
        || bp.settings.storage_detail_parent.is_some()
    {
        return false;
    }
    bp.open(Page::GameManage(id), now);
    // The aggregate supplied only an AppID; it does not inherit an SD/internal
    // mount picked on another Launcher visit. The real Manage page still owns
    // its existing explicit Slot picker and all operation authorization.
    let opened = bp.page() == Page::GameManage(id);
    if opened {
        clear_old_visit(bp);
    }
    opened
}

pub(super) fn open_storage_top_app(bp: &mut BigPicture, id: model::AppId, now: f64) -> bool {
    open_storage_top_app_with(bp, id, now, |_bp| {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            _bp.slot = Default::default();
        }
    })
}

pub(super) fn storage_details_entry_row(receipt: Instant, entry: &StorageEntry, drive_label: &str) -> Row {
    Row::Button {
        key: storage_details::entry_key(&entry.path),
        icon: icons::DRIVES,
        label: format!("{} · {drive_label} · {}", t!("Library details"), entry.path.display()),
        danger: false,
        checked: false,
        act: Act::EnterStorageDetails(storage_details::ReadOnlyLibrarySelection::from_visible_row(receipt, &entry.path)),
    }
}

pub(super) fn storage_details_scope(bp: &BigPicture) -> bool {
    let usable = bp.is_steam_skin() && matches!(bp.page(), Page::Settings) && bp.settings.section == STORAGE
        && !bp.osk_open() && !bp.settings.network_details.is_open()
        && !bp.settings.steam_theme_nav.is_open() && bp.settings.eject_confirm.is_none()
        && bp.settings.signout_guard.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let usable = usable && bp.settings.wifi_modal.is_none();
    usable
}

pub(super) fn storage_details_open(bp: &BigPicture) -> bool {
    storage_details_scope(bp) && bp.settings.storage_detail_parent.is_some()
}

pub(super) fn enter_storage_details(
    bp: &mut BigPicture, current_roots: &[PathBuf], now: Instant,
    selected: storage_details::ReadOnlyLibrarySelection,
) -> bool {
    if !storage_details_scope(bp) || bp.settings.storage_detail_parent.is_some() {
        return false;
    }
    let Some((receipt, entries)) = usable_storage_cache(&bp.settings, current_roots, now) else { return false };
    if selected.resolve(Some(receipt), entries, storage_entry_root).is_err() {
        return false;
    }
    let old_index = bp.settings.last_row_index;
    let scroll = bp.scroller("rows");
    let finite = |value: f32| if value.is_finite() { value.max(0.0) } else { 0.0 };
    let parent = StorageDetailParent {
        selected,
        row_index: old_index,
        pos: finite(scroll.pos),
        target: finite(scroll.target),
    };
    bp.settings.storage_detail_parent = Some(parent);
    bp.settings.storage_transition_focus = Some((storage_details::back_id(), Some(0)));
    let scroll = bp.scroller("storage-details");
    scroll.pos = 0.0;
    scroll.target = 0.0;
    true
}

pub(super) fn close_storage_details(bp: &mut BigPicture) -> bool {
    // This is the shared storage Back hook, before the launcher's page pop (both skins).
    if dismiss_library_review(bp) { return true; }
    if !storage_details_open(bp) {
        return false;
    }
    let Some(parent) = bp.settings.storage_detail_parent.take() else { return false };
    let row = storage_details::entry_id(parent.selected.root());
    bp.settings.storage_transition_focus = Some((row, parent.row_index));
    bp.settings.storage_return_expected = Some(row);
    bp.settings.rows_paused = Some(row);
    let scroll = bp.scroller("rows");
    scroll.pos = parent.pos;
    scroll.target = parent.target;
    true
}

pub(super) fn apply_storage_transition_focus(bp: &mut BigPicture) {
    if let Some((id, index)) = bp.settings.storage_transition_focus.take() {
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = index;
    }
}

pub(super) fn check_storage_return_row(bp: &mut BigPicture, rows: &[Row]) {
    let Some(expected) = bp.settings.storage_return_expected.take() else { return };
    let exists = rows.iter().any(|row| match row {
        Row::Button { act: Act::EnterStorageDetails(selected), .. } =>
            storage_details::entry_id(selected.root()) == expected,
        _ => false,
    });
    if !exists {
        // If the root vanished, select the neutral Storage category, never
        // another library's actionable row.
        let neutral = nav_id(STORAGE);
        bp.focus.current = Some(neutral);
        bp.settings.last_focus = Some(neutral);
        bp.settings.last_row_index = None;
        bp.settings.rows_paused = None;
    }
}

#[cfg(test)]
pub(super) fn storage_details_view(
    settings: &SettingsState, current_roots: &[PathBuf], now: Instant,
    selected: &storage_details::ReadOnlyLibrarySelection,
) -> Option<(Instant, storage_details::DetailView)> {
    let snapshot = storage_volume_snapshot(settings, current_roots, now, selected);
    let storage_details::VolumeSnapshot::Ready { receipt, entries } = snapshot else { return None };
    let view = storage_details::observed_view_for_test(selected,
        storage_details::VolumeSnapshot::Ready { receipt, entries }, observed_storage_summary)?;
    Some((receipt, view))
}

fn observed_storage_summary(entry: &StorageEntry) -> String {
    format_storage_detail(entry.summary, entry.breakdown.free_space_bytes
        .filter(|_| entry.breakdown.library == entry.path))
}

/// Observe only the receipt the user opened; a newer pass must be opened anew.
fn storage_volume_snapshot<'a>(
    settings: &'a SettingsState, current_roots: &[PathBuf], now: Instant,
    selected: &storage_details::ReadOnlyLibrarySelection,
) -> storage_details::VolumeSnapshot<'a> {
    use storage_details::{Unavailable, VolumeSnapshot};
    let root = selected.root();
    if root.as_os_str().is_empty()
        || root.components().any(|c| matches!(c, std::path::Component::ParentDir))
        || !current_roots.iter().any(|candidate| candidate.as_path() == root)
    {
        return VolumeSnapshot::RootMissing;
    }
    if current_roots.iter().enumerate().any(|(i, root)| current_roots[..i].contains(root)) {
        return VolumeSnapshot::Duplicate;
    }
    if settings.storage_rx.is_some() {
        return VolumeSnapshot::Scanning;
    }
    if settings.cache_clearing {
        return VolumeSnapshot::Unavailable;
    }
    let Some((receipt, entries, _)) = settings.storage_cache.as_ref() else {
        return VolumeSnapshot::Unavailable;
    };
    if now.checked_duration_since(*receipt).is_none_or(|age| age > STORAGE_DETAILS_MAX_AGE) {
        return VolumeSnapshot::Expired;
    }
    if entries.iter().enumerate().any(|(i, entry)| {
        entries[..i].iter().any(|other| other.path == entry.path)
    }) {
        return VolumeSnapshot::Duplicate;
    }
    let entry = match selected.resolve(Some(*receipt), entries, storage_entry_root) {
        Ok(entry) => entry,
        Err(Unavailable::NoUsableSnapshot) => return VolumeSnapshot::Unavailable,
        Err(Unavailable::SnapshotChanged) => return VolumeSnapshot::Expired,
        Err(Unavailable::RootMissing) => return VolumeSnapshot::RootMissing,
        Err(Unavailable::DuplicateRoot) => return VolumeSnapshot::Duplicate,
    };
    if entries.len() != current_roots.len()
        || entries.iter().any(|entry| !current_roots.contains(&entry.path))
    {
        return VolumeSnapshot::Unavailable;
    }
    VolumeSnapshot::Ready { receipt: *receipt, entries: std::slice::from_ref(entry) }
}

#[cfg(test)]
mod volume_snapshot_tests {
    use super::*;
    use storage_details::VolumeSnapshot;

    fn entry(path: &std::path::Path) -> StorageEntry {
        StorageEntry {
            path: path.to_owned(), free_bytes: None, summary: Default::default(),
            breakdown: Default::default(), per_game: Default::default(), cached_copies: vec![],
            orphaned: Default::default(), mount_summary: Default::default(),
            verified_removable_mount: None,
        }
    }

    #[test]
    fn w12_root_details_expose_only_its_received_slice_and_never_retarget() {
        let mut bp = BigPicture::default();
        let now = Instant::now();
        let roots = [PathBuf::from("/fixture/internal"), PathBuf::from("/fixture/removable")];
        let selected = storage_details::ReadOnlyLibrarySelection::from_visible_row(now, &roots[1]);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Unavailable));
        bp.settings.storage_cache = Some((now, roots.iter().map(|r| entry(r)).collect(), 0));
        let VolumeSnapshot::Ready { receipt, entries } = storage_volume_snapshot(&bp.settings, &roots, now, &selected)
        else { panic!("current same-root receipt"); };
        assert_eq!(receipt, now);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, roots[1]);

        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots[..1], now, &selected), VolumeSnapshot::RootMissing));
        let duplicate = [roots[1].clone(), roots[1].clone()];
        assert!(matches!(storage_volume_snapshot(&bp.settings, &duplicate, now, &selected), VolumeSnapshot::Duplicate));
        bp.settings.storage_cache.as_mut().unwrap().1.push(entry(&roots[1]));
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Duplicate));
        bp.settings.storage_cache.as_mut().unwrap().1.pop();

        let (_tx, rx) = std::sync::mpsc::channel();
        bp.settings.storage_rx = Some(rx);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Scanning));
        bp.settings.storage_rx = None;
        bp.settings.cache_clearing = true;
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Unavailable));
        bp.settings.cache_clearing = false;
        let expired = now + STORAGE_DETAILS_MAX_AGE + Duration::from_millis(1);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, expired, &selected), VolumeSnapshot::Expired));

        let replacement = now + Duration::from_secs(1);
        bp.settings.storage_cache.as_mut().unwrap().0 = replacement;
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Expired));
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, replacement, &selected), VolumeSnapshot::Expired));
        let new_selection = storage_details::ReadOnlyLibrarySelection::from_visible_row(replacement, &roots[1]);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, replacement, &new_selection), VolumeSnapshot::Ready { .. }));
    }
}

/// Observe only the receipt the user opened; a newer pass must be opened anew.
fn storage_volume_snapshot<'a>(
    settings: &'a SettingsState, current_roots: &[PathBuf], now: Instant,
    selected: &storage_details::ReadOnlyLibrarySelection,
) -> storage_details::VolumeSnapshot<'a> {
    use storage_details::{Unavailable, VolumeSnapshot};
    let root = selected.root();
    if root.as_os_str().is_empty()
        || root.components().any(|c| matches!(c, std::path::Component::ParentDir))
        || !current_roots.iter().any(|candidate| candidate.as_path() == root)
    {
        return VolumeSnapshot::RootMissing;
    }
    if current_roots.iter().enumerate().any(|(i, root)| current_roots[..i].contains(root)) {
        return VolumeSnapshot::Duplicate;
    }
    if settings.storage_rx.is_some() {
        return VolumeSnapshot::Scanning;
    }
    if settings.cache_clearing {
        return VolumeSnapshot::Unavailable;
    }
    let Some((receipt, entries, _)) = settings.storage_cache.as_ref() else {
        return VolumeSnapshot::Unavailable;
    };
    if now.checked_duration_since(*receipt).is_none_or(|age| age > STORAGE_DETAILS_MAX_AGE) {
        return VolumeSnapshot::Expired;
    }
    if entries.iter().enumerate().any(|(i, entry)| {
        entries[..i].iter().any(|other| other.path == entry.path)
    }) {
        return VolumeSnapshot::Duplicate;
    }
    let entry = match selected.resolve(Some(*receipt), entries, storage_entry_root) {
        Ok(entry) => entry,
        Err(Unavailable::NoUsableSnapshot) => return VolumeSnapshot::Unavailable,
        Err(Unavailable::SnapshotChanged) => return VolumeSnapshot::Expired,
        Err(Unavailable::RootMissing) => return VolumeSnapshot::RootMissing,
        Err(Unavailable::DuplicateRoot) => return VolumeSnapshot::Duplicate,
    };
    if entries.len() != current_roots.len()
        || entries.iter().any(|entry| !current_roots.contains(&entry.path))
    {
        return VolumeSnapshot::Unavailable;
    }
    VolumeSnapshot::Ready { receipt: *receipt, entries: std::slice::from_ref(entry) }
}

#[cfg(test)]
mod volume_snapshot_tests {
    use super::*;
    use storage_details::VolumeSnapshot;

    fn entry(path: &std::path::Path) -> StorageEntry {
        StorageEntry {
            path: path.to_owned(), free_bytes: None, summary: Default::default(),
            breakdown: Default::default(), per_game: Default::default(), cached_copies: vec![],
            orphaned: Default::default(), mount_summary: Default::default(),
            verified_removable_mount: None,
        }
    }

    #[test]
    fn w12_root_details_expose_only_its_received_slice_and_never_retarget() {
        let mut bp = BigPicture::default();
        let now = Instant::now();
        let roots = [PathBuf::from("/fixture/internal"), PathBuf::from("/fixture/removable")];
        let selected = storage_details::ReadOnlyLibrarySelection::from_visible_row(now, &roots[1]);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Unavailable));
        bp.settings.storage_cache = Some((now, roots.iter().map(|r| entry(r)).collect(), 0));
        let VolumeSnapshot::Ready { receipt, entries } = storage_volume_snapshot(&bp.settings, &roots, now, &selected)
        else { panic!("current same-root receipt"); };
        assert_eq!(receipt, now);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, roots[1]);

        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots[..1], now, &selected), VolumeSnapshot::RootMissing));
        let duplicate = [roots[1].clone(), roots[1].clone()];
        assert!(matches!(storage_volume_snapshot(&bp.settings, &duplicate, now, &selected), VolumeSnapshot::Duplicate));
        bp.settings.storage_cache.as_mut().unwrap().1.push(entry(&roots[1]));
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Duplicate));
        bp.settings.storage_cache.as_mut().unwrap().1.pop();

        let (_tx, rx) = std::sync::mpsc::channel();
        bp.settings.storage_rx = Some(rx);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Scanning));
        bp.settings.storage_rx = None;
        bp.settings.cache_clearing = true;
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Unavailable));
        bp.settings.cache_clearing = false;
        let expired = now + STORAGE_DETAILS_MAX_AGE + Duration::from_millis(1);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, expired, &selected), VolumeSnapshot::Expired));

        let replacement = now + Duration::from_secs(1);
        bp.settings.storage_cache.as_mut().unwrap().0 = replacement;
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Expired));
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, replacement, &selected), VolumeSnapshot::Expired));
        let new_selection = storage_details::ReadOnlyLibrarySelection::from_visible_row(replacement, &roots[1]);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, replacement, &new_selection), VolumeSnapshot::Ready { .. }));
    }
}

pub(super) fn draw_cached_storage_details(
    bp: &mut BigPicture, ui: &Ui, view: Rect, pad: f32, scale: f32,
    current_roots: &[PathBuf], now: Instant,
) {
    let Some(parent) = bp.settings.storage_detail_parent.as_ref() else { return };
    let selection = parent.selected.clone();

    let s = primitives::sanitize_scale(scale);
    let clip = view.intersect(ui.clip_rect());
    if !clip.is_positive() { return; }
    let left = clip.left() + pad;
    let top = clip.top() + 8.0 * s;
    ui.painter().text(pos2(left, top), Align2::LEFT_TOP, t!("Library details"),
        w::font_bold(38.0 * s), steam_skin_settings::COLOR_TEXT_PRIMARY);
    let body = Rect::from_min_max(
        pos2(left, (top + 68.0 * s).min(clip.bottom())),
        pos2((clip.right() - pad).max(left), (clip.bottom() - 6.0 * s).max(top + 68.0 * s)),
    ).intersect(clip);
    if !body.is_positive() { return; }
    bp.preferred = Some(storage_details::back_id());
    let pos = bp.scroller("storage-details").pos;
    let origin = body.top() - pos;
    let snapshot = storage_volume_snapshot(&bp.settings, current_roots, now, &selection);
    if let storage_details::VolumeSnapshot::Ready { receipt, .. } = &snapshot {
        let next = STORAGE_DETAILS_MAX_AGE.saturating_sub(now.saturating_duration_since(*receipt));
        ui.ctx().request_repaint_after(next.max(Duration::from_millis(5)));
    }
    let result = storage_details::draw_observed(
        ui, &mut bp.focus, body, origin, s, ui.is_enabled(), &selection, snapshot,
        observed_storage_summary,
    );
    if result.back {
        if close_storage_details(bp) {
            ui.ctx().request_repaint();
        }
        return;
    }
    if !ui.is_enabled() {
        return;
    }
    let reveal = bp.focus.moved.then(|| bp.focus.focused()).flatten()
        .map(|(rect, _)| (rect.top() - origin, rect.bottom() - origin));
    let scroll = bp.scroller("storage-details");
    if ui.rect_contains_pointer(body) {
        scroll.target -= ui.input(|input| input.smooth_scroll_delta.y);
    }
    if let Some((start, end)) = reveal {
        scroll.reveal(start, end, body.height(), 16.0 * s);
    }
    scroll.clamp(result.next_y - origin, body.height());
    scroll.step(ui);
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct StorageEntry {
    pub(super) path: PathBuf,
    pub(super) free_bytes: Option<u64>,
    pub(super) summary: local::ContentSummary,
    pub(super) breakdown: local::storage_breakdown::LibraryStorageBreakdown,
    pub(super) per_game: std::collections::BTreeMap<model::AppId, local::storage_breakdown::PerGameStorageBreakdown>,
    pub(super) cached_copies: Vec<storage_details::CachedCopy>,
    pub(super) orphaned: local::storage_breakdown::OrphanedStorageSummary,
    pub(super) mount_summary: hardware_info::StorageMountSummary,
    pub(super) verified_removable_mount: Option<PathBuf>,
}

/// Aurora-local preferred default install drive (never mutates Steam VDFs).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct StorageUiPrefs {
    pub(super) default_library_path: Option<String>,
}

pub(super) const STORAGE_PREFS_FILENAME: &str = "storage_prefs.json";

const SPEEDS_KBPS: [u32; 7] = [1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000];
const CONNECTIONS: [u32; 6] = [4, 8, 16, 24, 32, 48];

#[derive(Clone)]
pub(super) struct StorageDetailParent {
    pub(super) selected: storage_details::ReadOnlyLibrarySelection,
    pub(super) row_index: Option<usize>,
    pub(super) pos: f32,
    pub(super) target: f32,
}

pub(super) const STORAGE_DETAILS_MAX_AGE: Duration = Duration::from_secs(15);

pub(super) fn gap8_download_key(row: &Row) -> &str {
    match row {
        Row::Choice { key, .. } | Row::Button { key, .. } | Row::Toggle { key, .. } => key,
        _ => "",
    }
}
