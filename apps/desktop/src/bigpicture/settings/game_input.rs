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
        entries.push(Item {
            choice: option.choice,
            title: caption(&option.label),
            kind: caption(&option.controller_type),
        });
    }
    entries
}

impl Item {
    pub(in crate::bigpicture) fn label(&self) -> String {
        let origin = source(&self.choice);
        if self.title.is_empty() || matches!(self.choice, BindingChoice::Template(TemplateChoice::BuiltIn(_))) {
            origin.to_string()
        } else {
            format!("{origin} · {}", self.title)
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
    fn same_name_layouts_use_choice_identity_and_are_scoped_to_a_visit() {
        let mut state = Selection::default();
        let visit = Visit { owner: 1, game: 7, opened: 42 };
        state.bind(visit, &BindingChoice::Auto);
        state.items = [11, 12].into_iter().map(|id| Item {
            choice: BindingChoice::Community(id), title: "同名".into(), kind: "pad".into(),
        }).collect();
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
