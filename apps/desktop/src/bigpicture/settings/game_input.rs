//! Per-game layout preferences. Selecting a preview never writes a binding.
use client::{BindingChoice, BuiltInTemplate, FamilyToggles, TemplateChoice};
use i18n::t;

fn source(binding: &BindingChoice) -> &'static str {
    match binding {
        BindingChoice::Auto => t!("Automatic (default)"),
        BindingChoice::LocalFile(_) => t!("Local layout file"),
        BindingChoice::Workshop(_) => t!("Workshop"),
        BindingChoice::Community(_) => t!("Community"),
        BindingChoice::Custom(_) => t!("Custom layout"),
        BindingChoice::Template(TemplateChoice::Installed(_)) => t!("Template"),
        BindingChoice::Template(TemplateChoice::BuiltIn(template)) => match template {
            BuiltInTemplate::Gamepad => t!("Gamepad"),
            BuiltInTemplate::Camera => t!("Gamepad + Gyro"),
            BuiltInTemplate::Keyboard => t!("WASD & Mouse"),
            BuiltInTemplate::Precision => t!("Precision Mouse"),
        },
    }
}

fn policy(mode: u8, families: &FamilyToggles) -> String {
    if mode == 2 {
        return t!("Steam Input is disabled for this game.").into();
    }
    if !client::resolve_steam_input(mode, families).enabled {
        return t!("All controller types are off in Controller settings.").into();
    }
    let types = [
        (families.xbox, "Xbox"),
        (families.playstation, "PlayStation"),
        (families.switch_pro, "Switch Pro"),
        (families.generic, t!("Generic")),
    ];
    let list = types.iter().filter_map(|&(on, name)| on.then_some(name)).collect::<Vec<_>>().join(" · ");
    t!("Allowed controller types · {types}", types = list)
}

fn describe(binding: &BindingChoice, mode: u8, families: &FamilyToggles) -> String {
    let label = source(binding);
    let saved = t!("Layout preference · {layout}", layout = label);
    let policy = policy(mode, families);
    // Do not infer game support from the saved layout.
    // This is a preference, not a receipt from the game.
    let gap = t!("In-game layout support depends on the game and launch method.");
    format!("{saved}\n{policy}\n{gap}")
}

pub(in crate::bigpicture) fn description(id: model::AppId, mode: u8) -> String {
    describe(&client::app_binding(id), mode, &client::controller_settings().families)
}

/// The game preference is shared by controllers. A device name or list
/// position is never a layout identifier.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::bigpicture) struct Visit {
    pub(in crate::bigpicture) owner: model::SteamId,
    pub(in crate::bigpicture) game: model::AppId,
    pub(in crate::bigpicture) opened: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::bigpicture) struct Item {
    pub(in crate::bigpicture) choice: BindingChoice,
    pub(in crate::bigpicture) title: String,
    pub(in crate::bigpicture) kind: String,
}

fn caption(raw: &str) -> String {
    raw.chars().filter(|ch| !ch.is_control() && !matches!(
        ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )).take(80).collect::<String>().trim().to_owned()
}

pub(in crate::bigpicture) fn catalog(options: Vec<client::BindingOption>) -> Vec<Item> {
    let mut entries = vec![Item { choice: BindingChoice::Auto, title: String::new(), kind: String::new() }];
    for option in options {
        if !matches!(option.choice, BindingChoice::Template(_) | BindingChoice::Custom(_) | BindingChoice::Community(_))
            || entries.iter().any(|entry| entry.choice == option.choice)
        {
            continue;
        }
        // Untitled managed entries fall back to a file basename in
        // input_config. Keep private layout and Workshop IDs out of labels.
        let basename = option.path.as_deref().and_then(|path| path.file_name()).and_then(|s| s.to_str());
        let title = if basename == Some(option.label.as_str()) { String::new() } else { caption(&option.label) };
        entries.push(Item {
            choice: option.choice,
            title,
            kind: caption(&option.controller_type),
        });
    }
    entries
}

impl Item {
    pub(in crate::bigpicture) fn matches_header(&self, title: Option<&str>, kind: Option<&str>) -> bool {
        self.kind == caption(kind.unwrap_or_default()) && self.title == caption(title.unwrap_or_default())
    }

    pub(in crate::bigpicture) fn label(&self) -> String {
        let origin = source(&self.choice);
        if self.title.is_empty() || matches!(self.choice, BindingChoice::Template(TemplateChoice::BuiltIn(_))) {
            origin.to_string()
        } else {
            // Translate known bundled template captions for display only.
            // Selection and verification always use the unmodified VDF title.
            let title = crate::builtin::settings_controller::template_display_title(&self.choice, &self.title);
            format!("{origin} · {title}")
        }
    }
}

#[derive(Default)]
pub(in crate::bigpicture) struct Selection {
    visit: Option<Visit>,
    saved: BindingChoice,
    pub(in crate::bigpicture) undo: Option<BindingChoice>,
    pub(in crate::bigpicture) items: Vec<Item>,
    pub(in crate::bigpicture) preview: Option<Item>,
}

impl Selection {
    pub(in crate::bigpicture) fn bind(&mut self, visit: Visit, saved: &BindingChoice) -> bool {
        if self.visit == Some(visit) && &self.saved == saved {
            return false;
        }
        *self = Self { visit: Some(visit), saved: saved.clone(), ..Self::default() };
        true
    }

    // Keep the catalog number visible all the way through confirmation.
    // Neither the ordinal nor the translated title participates in a save.
    pub(in crate::bigpicture) fn describe_choice(&self, choice: &BindingChoice) -> String {
        let Some((index, entry)) = self.items.iter().enumerate().find(|(_, item)| &item.choice == choice) else {
            return source(choice).to_string();
        };
        let mut label = format!("{}. {}", index + 1, entry.label());
        if !entry.kind.is_empty() {
            label.push_str(" · ");
            label.push_str(&entry.kind);
        }
        label
    }

    pub(in crate::bigpicture) fn select_previous(&mut self) -> bool {
        let Some(choice) = self.undo.clone() else { return false };
        self.preview = Some(self.items.iter().find(|e| e.choice == choice).cloned().unwrap_or(Item {
            choice, title: String::new(), kind: String::new(),
        }));
        true
    }

    pub(in crate::bigpicture) fn commit(
        &mut self, visit: Visit, current: &BindingChoice, write: impl FnOnce(&BindingChoice) -> bool,
    ) -> bool {
        let Some(item) = self.preview.as_ref() else { return false };
        if self.visit != Some(visit) || current != &self.saved || item.choice == self.saved
            || matches!(item.choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_))
        {
            return false;
        }
        let restoring = self.undo.as_ref() == Some(&item.choice);
        if !restoring && !self.items.contains(item) {
            return false;
        }
        if !write(&item.choice) {
            return false;
        }
        self.undo = (!restoring && !matches!(self.saved, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_)))
            .then(|| self.saved.clone());
        self.saved = item.choice.clone();
        self.preview = None;
        true
    }

    pub(in crate::bigpicture) fn select(&mut self, index: usize) -> bool {
        self.preview = self.items.get(index).cloned();
        self.preview.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_requires_the_original_owner_game_and_preference_and_can_undo_once() {
        let mut state = Selection::default();
        let visit = Visit { owner: 1, game: 7, opened: 42 };
        let old = BindingChoice::Community(8);
        state.bind(visit, &old);
        state.items = catalog(Vec::new());
        assert!(state.select(0));
        for wrong in [Visit { owner: 2, ..visit }, Visit { game: 8, ..visit }, Visit { opened: 43, ..visit }] {
            assert!(!state.commit(wrong, &old, |_| panic!("stale layout write")));
        }
        assert!(!state.commit(visit, &BindingChoice::Community(9), |_| unreachable!()));
        assert!(!state.commit(visit, &old, |_| false));
        assert!(state.undo.is_none());
        assert!(state.commit(visit, &old, |choice| *choice == BindingChoice::Auto));
        assert!(state.select_previous());
        assert!(state.commit(visit, &BindingChoice::Auto, |choice| *choice == old));
        assert!(!state.select_previous() && state.saved == old);
    }

    #[test]
    fn local_picker_never_rearms_external_files_or_workshop_downloads() {
        let visit = Visit { owner: 1, game: 7, opened: 42 };
        for old in [BindingChoice::Workshop(9), BindingChoice::LocalFile("external".into())] {
            let mut state = Selection::default();
            state.bind(visit, &old);
            state.items = catalog(Vec::new());
            assert!(state.select(0));
            assert!(state.commit(visit, &old, |_| true));
            assert!(state.undo.is_none() && !state.select_previous());
        }
    }

    #[test]
    fn changed_controller_or_title_invalidates_the_catalog_preview() {
        let item = Item { choice: BindingChoice::Community(10), title: "同名".into(), kind: "pad".into() };
        assert!(item.matches_header(Some(" 同名 "), Some("pad")));
        assert!(!item.matches_header(Some("同名"), Some("other")));
        assert!(!item.matches_header(Some("替换"), Some("pad")));
        assert!(!item.matches_header(None, Some("pad")));
    }

    #[test]
    fn same_name_layouts_use_choice_identity_and_are_scoped_to_a_visit() {
        let mut state = Selection::default();
        let visit = Visit { owner: 1, game: 7, opened: 42 };
        state.bind(visit, &BindingChoice::Auto);
        state.items = [11, 12].into_iter().map(|id| Item {
            choice: BindingChoice::Community(id), title: "同名".into(), kind: "pad".into(),
        }).collect();
        let first = state.describe_choice(&BindingChoice::Community(11));
        let second = state.describe_choice(&BindingChoice::Community(12));
        assert!(first.starts_with("1. ") && second.starts_with("2. ") && second.ends_with("pad"));
        assert!(!state.describe_choice(&BindingChoice::LocalFile("private.vdf".into())).contains("private"));
        assert!(state.select(1));
        assert!(matches!(state.preview.as_ref().unwrap().choice, BindingChoice::Community(12)));
        assert_eq!(state.saved, BindingChoice::Auto);
        assert!(state.bind(Visit { owner: 2, ..visit }, &BindingChoice::Auto));
        assert!(state.items.is_empty() && !state.select(1) && state.preview.is_none());
    }

    #[test]
    fn disabled_game_and_empty_global_policy_have_distinct_explanations() {
        let mut families = FamilyToggles { xbox: false, playstation: false, switch_pro: false, generic: false };
        assert_ne!(policy(1, &families), policy(2, &families));
        families.xbox = true;
        assert_eq!(policy(0, &families), policy(1, &families));
        assert!(policy(1, &families).contains("Xbox"));
        assert!(!policy(1, &families).contains("PlayStation"));
        assert!(!policy(2, &families).contains("Xbox"));
    }

    #[test]
    fn installed_templates_keep_their_source_caption_for_verification() {
        let cases: &[(&str, &str, &str)] = &[
            ("pad.vdf", "Gamepad With Camera Controls", t!("Gamepad With Camera Controls")),
            ("pad_lower.vdf", "Gamepad with Camera Controls", t!("Gamepad With Camera Controls")),
            ("fps.vdf", "Gamepad with High Precision Camera/Aim", t!("Gamepad with High Precision Camera/Aim")),
            ("flick.vdf", "Gamepad with Flick Stick", t!("Gamepad with Flick Stick")),
            ("deck_joy.vdf", "Gamepad with Joystick Trackpad", t!("Gamepad with Joystick Trackpad")),
            ("deck_mouse.vdf", "Gamepad with Mouse Trackpad", t!("Gamepad with Mouse Trackpad")),
            ("wasd.vdf", "Keyboard (WASD) and Mouse", t!("Keyboard (WASD) and Mouse")),
            ("mouse.vdf", "Mouse Only", t!("Mouse Only")),
            ("disabled.vdf", "Disabled", t!("Disabled")),
        ];
        let custom_id = BindingChoice::Custom("0123456789abcdef0123456789abcdef".to_owned().try_into().unwrap());
        for &(file, raw, expected) in cases {
            let mut item = Item {
                choice: BindingChoice::Template(TemplateChoice::Installed(String::from(file).try_into().unwrap())),
                title: raw.into(),
                kind: "gamepad".into(),
            };
            assert_eq!(item.label(), format!("{} · {}", t!("Template"), expected));
            assert_eq!(item.title, raw);
            assert!(item.matches_header(Some(raw), Some("gamepad")));
            assert!(!item.matches_header(Some("Different Title"), Some("gamepad")));

            item.choice = BindingChoice::Community(7);
            assert_eq!(item.label(), format!("{} · {raw}", t!("Community")));
            assert!(item.matches_header(Some(raw), Some("gamepad")));

            item.choice = custom_id.clone();
            assert_eq!(item.label(), format!("{} · {raw}", t!("Custom layout")));
            assert!(item.matches_header(Some(raw), Some("gamepad")));
        }

        let custom_template = Item {
            choice: BindingChoice::Template(TemplateChoice::Installed(String::from("vendor.vdf").try_into().unwrap())),
            title: "Vendor Custom Preset".into(),
            kind: "gamepad".into(),
        };
        assert_eq!(custom_template.label(), format!("{} · Vendor Custom Preset", t!("Template")));
        assert!(custom_template.matches_header(Some("Vendor Custom Preset"), Some("gamepad")));
    }

    #[test]
    fn source_exposes_neither_paths_nor_workshop_ids() {
        assert!(!source(&BindingChoice::LocalFile("test-only.vdf".into())).contains("test-only"));
        assert!(!source(&BindingChoice::Workshop(123456)).contains("123456"));
        for item in BuiltInTemplate::ALL {
            let binding = BindingChoice::Template(TemplateChoice::BuiltIn(item));
            assert_ne!(source(&binding), source(&BindingChoice::Auto));
        }
    }

    #[test]
    fn game_override_returning_to_global_reflects_current_families_and_auto_layout() {
        let families = FamilyToggles { xbox: false, playstation: true, switch_pro: true, generic: false };
        let disabled = describe(&BindingChoice::LocalFile("test-only.vdf".into()), 2, &families);
        assert!(disabled.contains(t!("Local layout file")));
        assert!(disabled.contains(t!("Steam Input is disabled for this game.")));
        assert!(!disabled.contains("PlayStation"));

        let global = describe(&BindingChoice::Auto, 0, &families);
        assert!(global.contains(t!("Automatic (default)")));
        assert!(global.contains("PlayStation · Switch Pro"));
        assert!(!global.contains("Xbox"));

        let none = FamilyToggles { xbox: false, playstation: false, switch_pro: false, generic: false };
        let global_off = describe(&BindingChoice::Auto, 0, &none);
        assert!(global_off.contains(t!("All controller types are off in Controller settings.")));
        assert!(!global_off.contains("PlayStation"));
    }
}
