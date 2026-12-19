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

/// Official SteamOS catalog order. Keep unsupported entries explicit rather
/// than routing them to unrelated live sections. Game Recording is Aurora's
/// additional real page, not one of the 28 entries from the source snapshot.
#[derive(Clone, Copy)]
pub(crate) enum RailEntry {
    Live(usize),
    Unavailable(&'static str, &'static str),
    Developer,
}

use RailEntry::{Developer, Live, Unavailable};

const OFFICIAL: &[RailEntry] = &[
    Live(host::GENERAL),
    Live(host::SYSTEM),
    Live(host::SECURITY),
    Live(host::INTERNET),
    Live(host::NOTIFICATIONS),
    Live(host::DISPLAY),
    Live(host::POWER),
    Live(host::AUDIO),
    Live(host::BLUETOOTH),
    Live(host::CONTROLLER),
    Live(host::KEYBOARD),
    Live(host::APPEARANCE),
    Unavailable("Friends & Chat", "好友与聊天"),
    Live(host::DOWNLOADS),
    Unavailable("Cloud", "云"),
    Unavailable("Family", "家庭"),
    Unavailable("Remote Play", "远程畅玩"),
    Live(host::STORAGE),
    Unavailable("Home", "主页"),
    Live(host::LIBRARY),
    Developer,
    Live(host::ACCOUNT),
    Live(host::OVERLAY),
    #[cfg(target_os = "linux")]
    Live(host::COMPATIBILITY),
    #[cfg(not(target_os = "linux"))]
    Unavailable("Compatibility", "兼容性"),
    Unavailable("Interface", "界面"),
    Unavailable("Music", "音乐"),
    Unavailable("Broadcast", "直播"),
    Unavailable("Voice", "语音"),
];

impl RailEntry {
    pub(crate) fn section(self) -> Option<usize> {
        if let Self::Live(index) = self { Some(index) } else { None }
    }

    pub(crate) fn unavailable_names(self) -> Option<(&'static str, &'static str)> {
        if let Self::Unavailable(en, zh) = self { Some((en, zh)) } else { None }
    }
}

pub(crate) fn rail_entries() -> impl Iterator<Item = RailEntry> {
    OFFICIAL.iter().copied()
        // The upstream Developer page only exists in developer mode. Aurora
        // has no such Settings mode or route; do not expose a dummy target.
        .filter(|entry| !matches!(entry, Developer))
        .chain(std::iter::once(Live(host::GAME_RECORDING)))
}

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
        assert_eq!(OFFICIAL.len(), 28);
        assert!(matches!(OFFICIAL[20], Developer));
        let mut by_section: Vec<_> = rail_entries().filter_map(RailEntry::section).collect();
        assert_eq!(&by_section[..3], &[host::GENERAL, host::SYSTEM, host::SECURITY]);
        assert_eq!(by_section.last(), Some(&host::GAME_RECORDING));
        by_section.sort_unstable();
        assert_eq!(by_section, (0..host::sections().len()).collect::<Vec<_>>());
        let gaps: Vec<_> = rail_entries().filter_map(RailEntry::unavailable_names)
            .map(|(en, _)| en).collect();
        assert_eq!(gaps, [
            "Friends & Chat", "Cloud", "Family", "Remote Play", "Home",
            #[cfg(not(target_os = "linux"))]
            "Compatibility",
            "Interface", "Music", "Broadcast", "Voice",
        ]);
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
