//! First M5 Settings journey, derived from the 1fa0506f category and Themes model.
//! Project real host rows; never copy their actions or manufacture settings.

use i18n::t;
use ui::icons;

use super::super::{self as host, Row};
use super::ThemeIntent;

pub(super) const THEME_ENTRY: &str = "appearance-open-themes";
pub(super) const THEME_CRUMB: &str = "subpage-breadcrumb";
pub(super) const SKIN: &str = "appearance-interface-skin";
pub(super) const DEFAULT_THEME: &str = "theme-default";

/// Visual order only. Original section, rail ID, action and scroll storage do not
/// depend on the position in this list. "In Game" is the existing OVERLAY category.
pub(super) const STEAM_SECTION_ORDER: &[usize] = &[
    host::GENERAL,
    host::SYSTEM,
    host::SECURITY,
    host::INTERNET,
    host::NOTIFICATIONS,
    host::DISPLAY,
    host::POWER,
    host::AUDIO,
    host::BLUETOOTH,
    host::CONTROLLER,
    host::KEYBOARD,
    host::APPEARANCE,
    host::DOWNLOADS,
    host::STORAGE,
    host::LIBRARY,
    host::ACCOUNT,
    host::OVERLAY,
    #[cfg(target_os = "linux")]
    host::COMPATIBILITY,
    host::GAME_RECORDING,
];

fn row_key(row: &Row) -> Option<&str> {
    match row {
        Row::Toggle { key, .. } | Row::Choice { key, .. } | Row::Button { key, .. } => Some(key),
        Row::Info { .. } | Row::StorageBar { .. } | Row::ColorPreview { .. } => None,
    }
}

fn is_theme(row: &Row) -> bool {
    row_key(row).is_some_and(|key| key.starts_with("theme-"))
}

fn navigation_row(key: &str, icon: &'static str, label: String, act: host::Act) -> Row {
    Row::Button {
        key: key.into(),
        icon,
        label,
        danger: false,
        checked: false,
        act,
    }
}

pub(super) fn project(section: usize, themes_open: bool, mut rows: Vec<Row>) -> Vec<Row> {
    // Keep every other category's established rows, in order, with their closures.
    if section != host::APPEARANCE {
        return rows;
    }
    let Some(first) = rows.iter().position(is_theme) else {
        return rows;
    };
    if themes_open {
        rows.retain(is_theme);
        rows.insert(
            0,
            navigation_row(
                THEME_CRUMB,
                icons::PALETTE,
                format!("{}  /  {}", t!("Customization"), t!("Themes")),
                host::Act::Themes(ThemeIntent::Back),
            ),
        );
    } else {
        // At the first real theme row, replace the partition with one actual route.
        rows.retain(|row| !is_theme(row));
        rows.insert(
            first,
            navigation_row(
                THEME_ENTRY,
                icons::PALETTE,
                t!("Themes").into(),
                host::Act::Themes(ThemeIntent::Enter),
            ),
        );
        if let Some(index) = rows.iter().position(|row| row_key(row) == Some(SKIN)) {
            if index != 0 {
                let skin = rows.remove(index);
                rows.insert(0, skin);
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(key: &str) -> Row {
        navigation_row(key, "", key.into(), host::act(|_, _, _| {}))
    }

    fn keys(rows: &[Row]) -> Vec<&str> {
        rows.iter().filter_map(row_key).collect()
    }

    #[test]
    fn official_visual_order_maps_to_each_unchanged_section_once() {
        let mut by_section = STEAM_SECTION_ORDER.to_vec();
        by_section.sort_unstable();
        assert_eq!(by_section, (0..host::sections().len()).collect::<Vec<_>>());
        assert_eq!(
            &STEAM_SECTION_ORDER[..3],
            &[host::GENERAL, host::SYSTEM, host::SECURITY]
        );
    }

    #[test]
    fn only_theme_keys_move_and_empty_page_gets_no_fake_entry() {
        let rows = || {
            vec![
                button("unrelated-one"),
                button(DEFAULT_THEME),
                button(SKIN),
                button("theme-opt-local-choice"),
                button("theme-reload"),
                button("unrelated-two"),
            ]
        };
        assert_eq!(
            keys(&project(host::APPEARANCE, false, rows())),
            [SKIN, "unrelated-one", THEME_ENTRY, "unrelated-two"],
        );
        assert_eq!(
            keys(&project(host::APPEARANCE, true, rows())),
            [
                THEME_CRUMB,
                DEFAULT_THEME,
                "theme-opt-local-choice",
                "theme-reload"
            ],
        );
        assert_eq!(
            keys(&project(host::APPEARANCE, false, vec![button(SKIN)])),
            [SKIN]
        );
        // Even a same-named key on another category cannot enter this subpage.
        assert_eq!(
            keys(&project(host::STORAGE, true, vec![button(DEFAULT_THEME)])),
            [DEFAULT_THEME]
        );
    }
}
